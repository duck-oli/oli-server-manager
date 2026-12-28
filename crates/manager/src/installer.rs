//! What `tools/installer.iss` asks of the exe, so that where things are, which places
//! will do and what may be removed is decided in one place. No window is opened, but
//! for the question of Windows that `allow` brings up. The exit code says how it
//! went, and a file what to tell the user.
//!
//! - `--setup folder <answer> <folder> <app's name>` writes where all is when setup is
//!   given one folder, a line each: program, servers, Java, cache.
//! - `--setup program-id <answer> <program>` identifies a resolved program directory.
//! - `--setup check <answer> <program before> <program> <servers> <java> <cache>`
//! - `--setup allow` with the words of `check`: has Windows ask for an administrator
//!   for the one folder, the one the program's folder is in, if `check` misses one,
//!   and checks again. Only after the user has pressed a button.
//! - `--setup write <answer> <program> <servers> <java> <cache>`
//!
//! In the last three an empty place stays as it is. `check` and `write` end with 3 if
//! the one folder takes an administrator.
//! - `--remove-data check|now <answer> [downloads] [records]`

use std::{
    ffi::OsString,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

use mcsm_core::{
    APP_ID, Error,
    paths::Paths,
    places::{self, Refused, Removal, Spots},
    rights::{self, Use},
};

use crate::{
    messages::explain,
    single::{self, Guard, Instance},
};

/// The exit codes.
const DONE: i32 = 0;
/// Nothing was changed, for the reason in the file.
const REFUSED: i32 = 1;
/// Something that was to be removed is left.
const LEFT: i32 = 2;
/// Nothing was changed: an administrator has to give the one folder first.
const NEEDS: i32 = 3;

/// The exit code, if the arguments are for this.
pub fn answer(args: impl Iterator<Item = OsString>) -> Option<i32> {
    answer_with(args, Paths::detect)
}

fn answer_with(
    args: impl Iterator<Item = OsString>,
    detect: impl FnOnce() -> mcsm_core::Result<Paths>,
) -> Option<i32> {
    let args: Vec<OsString> = args.collect();
    let (first, rest) = args.split_first()?;
    let command = match first.to_str() {
        Some("--setup") => true,
        Some("--remove-data") => false,
        _ => return None,
    };
    let [how, file, rest @ ..] = rest else {
        return Some(REFUSED);
    };
    let how = how.to_str().unwrap_or_default();
    let work = match (command, how, rest) {
        (true, "program-id", [_])
        | (true, "folder", [_, _])
        | (true, "check" | "allow", [_, _, _, _, _])
        | (true, "write", [_, _, _, _]) => set_up,
        (false, "check" | "now", _)
            if rest
                .iter()
                .all(|arg| arg == "downloads" || arg == "records") =>
        {
            remove_data
        }
        _ => return Some(REFUSED),
    };
    let Ok(mut file) = File::create_new(file) else {
        return Some(REFUSED);
    };
    let (code, said) = coded(match detect().map_err(Stop::from) {
        Ok(base) => work(&base, how, rest),
        Err(stop) => Err(stop),
    });
    // With the mark by which the installer knows UTF-8.
    Some(if write!(file, "\u{feff}{said}").is_err() && code == DONE {
        if matches!(how, "write" | "now") {
            LEFT
        } else {
            REFUSED
        }
    } else {
        code
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Refused(String),
    Left(String),
    /// An administrator has to give the one folder.
    Needs(String),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Stop {
        let notice = explain(&error);
        Stop::Refused(format!("{} {}", notice.what, notice.fix))
    }
}

type Said = Result<String, Stop>;

/// What setup is told of the places. Only the one folder is one that Windows is
/// asked for: what another takes rights for is refused.
fn told(result: mcsm_core::Result<()>, one: Option<&Path>) -> Said {
    match result {
        Ok(()) => Ok(String::new()),
        Err(error) => {
            let asked = matches!(
                &error,
                Error::NeedsRights { folder, .. } if Some(folder.as_path()) == one
            );
            let stop = Stop::from(error);
            Err(match stop {
                Stop::Refused(why) if asked => Stop::Needs(why),
                stop => stop,
            })
        }
    }
}

/// Has the one folder given, if that is what `check` misses, and checks again.
/// Windows is asked once at most.
fn allow(
    check: impl Fn() -> mcsm_core::Result<()>,
    one: Option<&Path>,
    give: impl FnOnce(&Path) -> mcsm_core::Result<()>,
) -> Said {
    let checked = told(check(), one);
    let Some(folder) = one.filter(|_| matches!(checked, Err(Stop::Needs(_)))) else {
        return checked;
    };
    give(folder)?;
    match told(check(), one) {
        // Given, and still not to be written to.
        Err(Stop::Needs(_)) => Err(Stop::from(Error::RightsNotTaken)),
        checked => checked,
    }
}

/// The exit code and what goes into the answer.
fn coded(said: Said) -> (i32, String) {
    match said {
        Ok(said) => (DONE, said),
        Err(Stop::Refused(why)) => (REFUSED, why),
        Err(Stop::Left(what)) => (LEFT, what),
        Err(Stop::Needs(why)) => (NEEDS, why),
    }
}

fn set_up(base: &Paths, how: &str, args: &[OsString]) -> Said {
    set_up_as(APP_ID, base, how, args)
}

/// `set_up`, where the app that must not run is `app`.
fn set_up_as(app: &str, base: &Paths, how: &str, args: &[OsString]) -> Said {
    let args: Vec<PathBuf> = args.iter().map(PathBuf::from).collect();
    let spots = |program: &Path, rest: &[PathBuf]| match rest {
        [servers, java, cache] => Ok(Spots {
            program: Some(program.to_path_buf()),
            servers: servers.clone(),
            java: java.clone(),
            cache: cache.clone(),
        }),
        _ => Err(unknown()),
    };
    match (how, args.as_slice()) {
        ("program-id", [program]) => {
            let (volume, file, created) = places::program_identity(program)?;
            Ok(format!("{volume}:{file}:{created}"))
        }
        ("folder", [folder, name]) => {
            let name = name.to_string_lossy();
            let spots = places::in_one_folder(folder, &name)?;
            let program = spots.program.unwrap_or_default();
            let lines = [program, spots.servers, spots.java, spots.cache];
            Ok(lines.map(|dir| dir.display().to_string()).join("\r\n"))
        }
        ("check" | "allow", [before, program, rest @ ..]) => {
            let mut present = Spots::present(base);
            present.program = Some(before.clone());
            let wanted = spots(program, rest)?.keeping(&present);
            let check = || places::check(base, &present, &wanted);
            let one = program.parent();
            if how == "check" {
                told(check(), one)
            } else {
                allow(check, one, |folder| {
                    rights::allow(base, folder, Use::Program)
                })
            }
        }
        ("write", [program, rest @ ..]) => {
            let _guard = alone(app)?;
            told(places::take(base, &spots(program, rest)?), program.parent())
        }
        _ => Err(unknown()),
    }
}

fn remove_data(base: &Paths, how: &str, args: &[OsString]) -> Said {
    let mut what = Removal::default();
    for arg in args {
        match arg.to_str() {
            Some("downloads") => what.downloads = true,
            Some("records") => what.records = true,
            _ => return Err(unknown()),
        }
    }
    match how {
        "check" => {
            if single::runs(APP_ID) {
                return Err(runs());
            }
            places::check_removal(base, what)?;
            Ok(String::new())
        }
        "now" => {
            let _guard = alone(APP_ID)?;
            if places::remove(base, what)? {
                Ok(String::new())
            } else {
                let left = "지우지 못한 것이 있습니다. 다른 프로그램이 쓰고 있거나 드라이브가 \
                            연결되어 있지 않을 수 있습니다.";
                Err(Stop::Left(left.to_string()))
            }
        }
        _ => Err(unknown()),
    }
}

/// Keeps the app from being started meanwhile.
fn alone(app: &str) -> Result<Guard, Stop> {
    match single::acquire(app, true, || {}) {
        Ok(Instance::First(guard)) => Ok(guard),
        _ => Err(runs()),
    }
}

fn runs() -> Stop {
    Stop::Refused("구동기가 켜져 있습니다. 구동기를 끝낸 뒤 다시 하세요.".to_string())
}

fn unknown() -> Stop {
    let why = Error::BadPlace(Refused::NotFull(places::Spot::Program));
    Stop::from(why)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use mcsm_core::rights::Never;

    use super::*;

    fn args(of: &[&str]) -> Vec<OsString> {
        of.iter().map(OsString::from).collect()
    }

    fn base(root: &Path) -> Paths {
        Paths::with_roots(&root.join("home"), &root.join("local"))
    }

    #[test]
    fn a_usual_start_is_none_of_this() {
        for usual in [&[][..], &["--demo"], &["--updated", "4"], &["read"]] {
            assert_eq!(answer(args(usual).into_iter()), None);
        }
        // Without the rest it is refused rather than taken for a start.
        assert_eq!(answer(args(&["--setup"]).into_iter()), Some(REFUSED));
        assert_eq!(
            answer(args(&["--remove-data", "now"]).into_iter()),
            Some(REFUSED)
        );
    }

    #[test]
    fn neither_installer_command_overwrites_an_existing_answer() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("answer");
        for flag in ["--setup", "--remove-data"] {
            std::fs::write(&file, "keep").unwrap();
            let command = [flag.into(), "invalid".into(), file.clone().into_os_string()];
            assert_eq!(answer(command.into_iter()), Some(REFUSED));
            assert_eq!(std::fs::read(&file).unwrap(), b"keep");
        }
    }

    #[test]
    fn a_response_path_must_be_reserved_before_accessing_the_profile() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("answer");
        let paths = base(home.path());
        let folder = [
            "--setup".into(),
            "folder".into(),
            file.clone().into_os_string(),
            home.path().join("one").into_os_string(),
            "oli".into(),
        ];
        assert_eq!(
            answer_with(folder.into_iter(), || {
                assert!(file.is_file());
                Ok(paths)
            }),
            Some(DONE)
        );
        let setup = [
            "--setup".into(),
            "write".into(),
            file.into_os_string(),
            "program".into(),
            "servers".into(),
            "java".into(),
            "cache".into(),
        ];
        assert_eq!(
            answer_with(setup.into_iter(), || panic!("profile accessed")),
            Some(REFUSED)
        );
        let missing = home.path().join("missing").join("answer");
        let remove = [
            "--remove-data".into(),
            "now".into(),
            missing.into_os_string(),
            "records".into(),
        ];
        assert_eq!(
            answer_with(remove.into_iter(), || panic!("profile accessed")),
            Some(REFUSED)
        );
    }

    /// A folder, spelled as the records spell it.
    fn resolved(path: &Path) -> PathBuf {
        let real = std::fs::canonicalize(path).unwrap();
        PathBuf::from(real.to_str().unwrap().trim_start_matches(r"\\?\"))
    }

    /// What 0.1.0 left when it ended after the rename of a move of Java from `a` to
    /// `b` in `root`, before its last write.
    fn cut_off(base: &Paths, root: &Path) -> (PathBuf, PathBuf) {
        let (a, b) = (root.join("a"), root.join("b"));
        let from = a.join("oli-server-manager-java");
        let to = b.join("oli-server-manager-java");
        std::fs::create_dir_all(from.join("jre")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::create_dir_all(&base.state).unwrap();
        let id = places::program_identity(&from).unwrap();
        std::fs::rename(&from, &to).unwrap();
        let owned = |path: &Path| serde_json::json!({ "path": path, "id": id });
        let journal = serde_json::json!({
            "java": { "parent": a, "id": id },
            "moving": {
                "what": "java", "to": b, "source": owned(&from), "target": owned(&to),
                "wrapper": null, "leaves": [owned(&from)], "copy": false,
            },
        });
        std::fs::write(base.state.join("places.json"), journal.to_string()).unwrap();
        (a, b)
    }

    /// What setup over an installation says to `write`: an empty word for each place
    /// that was not named. `app` is the one that must not run.
    fn write(app: &str, base: &Paths, root: &Path, places: [&str; 3]) -> Said {
        let program = root.join("app").display().to_string();
        let [servers, java, cache] = places;
        set_up_as(app, base, "write", &args(&[&program, servers, java, cache]))
    }

    fn app_of(test: &str) -> String {
        format!("mcsm-test-{}-{test}", std::process::id())
    }

    #[test]
    fn an_upgrade_without_wishes_leaves_a_finished_move_where_it_went() {
        let root = tempfile::tempdir().unwrap();
        let (base, real) = (base(root.path()), resolved(root.path()));
        let (a, b) = cut_off(&base, &real);
        write(&app_of("finished"), &base, &real, ["", "", ""]).unwrap();
        assert!(b.join("oli-server-manager-java").join("jre").is_dir());
        assert!(!a.join("java").exists());
        assert_eq!(Spots::present(&base).java, b);
    }

    #[test]
    fn over_an_installation_a_place_that_is_named_still_moves() {
        let root = tempfile::tempdir().unwrap();
        let (base, real) = (base(root.path()), resolved(root.path()));
        let (_, b) = cut_off(&base, &real);
        let c = real.join("c");
        let java = c.display().to_string();
        write(&app_of("named"), &base, &real, ["", &java, ""]).unwrap();
        assert!(c.join("java").join("jre").is_dir());
        assert!(!b.join("oli-server-manager-java").exists());
        assert_eq!(Spots::present(&base).java, c);
    }

    #[test]
    fn a_move_made_after_setup_began_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let (base, real) = (base(root.path()), resolved(root.path()));
        let (first, second) = (real.join("first"), real.join("second"));
        places::change(&base, places::Kind::Java, &first).unwrap();
        // Setup has begun by now, and the app moves Java before it gets to write.
        let paths = places::open(&base).unwrap();
        places::change(&paths, places::Kind::Java, &second).unwrap();
        write(&app_of("meanwhile"), &base, &real, ["", "", ""]).unwrap();
        assert_eq!(Spots::present(&base).java, second);
    }

    #[test]
    fn while_the_app_runs_nothing_is_written() {
        let root = tempfile::tempdir().unwrap();
        let (base, real) = (base(root.path()), resolved(root.path()));
        cut_off(&base, &real);
        let file = base.state.join("places.json");
        let before = std::fs::read(&file).unwrap();
        let app = app_of("running");
        let running = alone(&app).unwrap();
        assert_eq!(write(&app, &base, &real, ["", "", ""]), Err(runs()));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        drop(running);
    }

    #[test]
    fn where_a_move_cannot_be_settled_no_wish_is_taken() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let (base, real) = (base(root.path()), resolved(root.path()));
        let (a, _) = cut_off(&base, &real);
        let file = base.state.join("places.json");
        let before = std::fs::read(&file).unwrap();
        // Read by another program, which lets no one replace it.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&file)
            .unwrap();
        let servers = real.join("servers").display().to_string();
        let was = a.display().to_string();
        let own = base.java.parent().unwrap().display().to_string();
        let app = app_of("unsettled");
        for places in [[&servers, &was, &own], [&servers, &String::new(), &own]] {
            let said = write(&app, &base, &real, places.map(String::as_str));
            assert!(matches!(said, Err(Stop::Refused(_))), "{said:?}");
        }
        drop(held);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert!(!base.state.join("settings.json").exists());
    }

    #[test]
    fn what_is_checked_is_what_the_app_uses() {
        let root = tempfile::tempdir().unwrap();
        let base = base(root.path());
        let at = |name: &str| root.path().join(name).display().to_string();
        let (program, servers) = (at("프로그램"), at("내 서버"));
        let places = [servers.as_str(), &at("자바 a"), &at("캐시 b")];
        let all = args(&[&program, &program, places[0], places[1], places[2]]);
        set_up(&base, "check", &all).unwrap();
        let inside = args(&[&program, &at("내 서버/a"), places[0], places[1], places[2]]);
        let Err(Stop::Refused(why)) = set_up(&base, "check", &inside) else {
            panic!("the app is in the folder of the servers");
        };
        assert!(
            why.starts_with("구동기 위치가 서버 위치와 겹칩니다."),
            "{why}"
        );
        // Nothing was made or written by that.
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        assert!(matches!(
            set_up(&base, "check", &all[1..]),
            Err(Stop::Refused(_))
        ));
    }

    #[test]
    fn one_folder_is_told_as_the_four_places() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("answer");
        let one = root.path().join("모음 a");
        let command = [
            "--setup".into(),
            "folder".into(),
            file.clone().into_os_string(),
            one.clone().into_os_string(),
            "oli".into(),
        ];
        let paths = base(root.path());
        assert_eq!(
            answer_with(command.into_iter(), || Ok(paths.clone())),
            Some(DONE)
        );
        let said = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = said.trim_start_matches('\u{feff}').lines().collect();
        let at = |dir: PathBuf| dir.display().to_string();
        let four = [
            at(one.join("app")),
            at(one.join("servers")),
            at(one.clone()),
            at(one),
        ];
        assert_eq!(lines, four);
        assert!(matches!(
            set_up(&paths, "folder", &args(&["games", "oli"])),
            Err(Stop::Refused(_))
        ));
    }

    const ONE: &str = r"C:\Program Files\oli";
    /// The three texts of the design that setup shows.
    const DECLINED: &str = "관리자 권한을 허용하지 않아 이 폴더를 쓸 수 없습니다. \
                            다시 시도하거나 다른 폴더를 고르세요.";
    const NEVER: &str = "Windows가 쓰는 폴더입니다. 다른 폴더를 고르세요.";
    const NOT_TAKEN: &str = "이 폴더의 권한을 바꾸지 못했습니다. 다른 폴더를 고르세요.";

    fn needs(folder: &str) -> mcsm_core::Result<()> {
        Err(Error::NeedsRights {
            folder: folder.into(),
            what: Use::Program,
        })
    }

    fn refused(why: &str) -> Said {
        Err(Stop::Refused(why.to_string()))
    }

    #[test]
    fn check_tells_apart_what_will_do_what_takes_rights_and_what_never_will() {
        let one = Some(Path::new(ONE));
        assert_eq!(told(Ok(()), one), Ok(String::new()));
        let wanted = Err(Stop::Needs(DECLINED.to_string()));
        assert_eq!(told(needs(ONE), one), wanted);
        // Windows is asked for the one folder the user chose and for no other.
        assert_eq!(told(needs(r"D:\java"), one), refused(DECLINED));
        assert_eq!(told(needs(ONE), None), refused(DECLINED));
        let never = Err(Error::NoRights(Never::System));
        assert_eq!(told(never, one), refused(NEVER));
    }

    #[test]
    fn allow_has_windows_asked_once_for_the_one_folder_and_looks_again() {
        let one = Some(Path::new(ONE));
        let asked = Cell::new(0);
        let give = |folder: &Path| {
            assert_eq!(folder, Path::new(ONE));
            asked.set(asked.get() + 1);
            Ok(())
        };
        // Given, and all is well then.
        let check = || match asked.get() {
            0 => needs(ONE),
            _ => Ok(()),
        };
        assert_eq!(allow(check, one, give), Ok(String::new()));
        assert_eq!(asked.get(), 1);
        // Given, and still not to be written to: Windows is not asked again.
        asked.set(0);
        assert_eq!(allow(|| needs(ONE), one, give), refused(NOT_TAKEN));
        assert_eq!(asked.get(), 1);
        // Said no to, or it did not work.
        let declined = |_: &Path| Err(Error::RightsDeclined);
        assert_eq!(allow(|| needs(ONE), one, declined), refused(DECLINED));
        let failed = |_: &Path| Err(Error::RightsNotTaken);
        assert_eq!(allow(|| needs(ONE), one, failed), refused(NOT_TAKEN));
        // Nothing is asked for what will do, what never will, or another folder.
        let never = |_: &Path| panic!("Windows was asked");
        assert_eq!(allow(|| Ok(()), one, never), Ok(String::new()));
        let system = || Err(Error::NoRights(Never::System));
        assert_eq!(allow(system, one, never), refused(NEVER));
        assert_eq!(allow(|| needs(r"D:\java"), one, never), refused(DECLINED));
    }

    #[test]
    fn what_takes_rights_has_an_exit_code_of_its_own() {
        let said = |stop: Stop| coded(Err(stop));
        assert_eq!(coded(Ok("a".to_string())), (0, "a".to_string()));
        assert_eq!(said(Stop::Refused("b".into())), (1, "b".to_string()));
        assert_eq!(said(Stop::Left("c".into())), (2, "c".to_string()));
        assert_eq!(said(Stop::Needs("d".into())), (3, "d".to_string()));
    }

    /// Over an installation setup names the program and no other place.
    #[test]
    fn check_and_allow_take_the_same_words_and_an_empty_place_stays() {
        let root = tempfile::tempdir().unwrap();
        let paths = base(root.path());
        let program = root.path().join("one").join("app").into_os_string();
        for how in ["check", "allow"] {
            let command = [
                "--setup".into(),
                how.into(),
                root.path().join(how).into_os_string(),
                program.clone(),
                program.clone(),
                "".into(),
                "".into(),
                "".into(),
            ];
            // Nothing takes rights here, so Windows is not asked.
            let code = answer_with(command.into_iter(), || Ok(paths.clone()));
            assert_eq!(code, Some(DONE), "{how}");
        }
        let short = ["--setup", "allow", "answer", "a", "b", "c", "d"];
        assert_eq!(answer(args(&short).into_iter()), Some(REFUSED));
    }

    #[test]
    fn only_known_words_name_what_is_removed() {
        let root = tempfile::tempdir().unwrap();
        let base = base(root.path());
        std::fs::create_dir_all(&base.java).unwrap();
        for wrong in [&["all"][..], &["downloads", "servers"]] {
            assert!(remove_data(&base, "now", &args(wrong)).is_err());
        }
        assert!(remove_data(&base, "later", &args(&["downloads"])).is_err());
        assert!(base.java.exists());
    }

    #[test]
    fn it_does_not_go_on_while_the_app_runs() {
        let app = format!("mcsm-test-{}-installer", std::process::id());
        let first = alone(&app).unwrap();
        assert_eq!(alone(&app).err(), Some(runs()));
        drop(first);
        alone(&app).unwrap();
    }
}
