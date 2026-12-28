//! What `tools/installer.iss` asks of the exe, so that where things are, which places
//! will do and what may be removed is decided in one place. No window is opened. The
//! exit code says how it went, and a file what to tell the user.
//!
//! - `--setup folder <answer> <folder> <app's name>` writes where all is when setup is
//!   given one folder, a line each: program, servers, Java, cache.
//! - `--setup program-id <answer> <program>` identifies a resolved program directory.
//! - `--setup check <answer> <program before> <program> <servers> <java> <cache>`
//! - `--setup write <answer> <program> <servers> <java> <cache>`, where an empty place
//!   stays as it is.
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
        | (true, "check", [_, _, _, _, _])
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
    let (code, said) = match detect().map_err(Stop::from) {
        Ok(base) => match work(&base, how, rest) {
            Ok(said) => (DONE, said),
            Err(Stop::Refused(why)) => (REFUSED, why),
            Err(Stop::Left(what)) => (LEFT, what),
        },
        Err(Stop::Refused(why) | Stop::Left(why)) => (REFUSED, why),
    };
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
}

impl From<Error> for Stop {
    fn from(error: Error) -> Stop {
        let notice = explain(&error);
        Stop::Refused(format!("{} {}", notice.what, notice.fix))
    }
}

type Said = Result<String, Stop>;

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
        ("check", [before, program, rest @ ..]) => {
            let mut present = Spots::present(base);
            present.program = Some(before.clone());
            places::check(base, &present, &spots(program, rest)?)?;
            Ok(String::new())
        }
        ("write", [program, rest @ ..]) => {
            let _guard = alone(app)?;
            places::take(base, &spots(program, rest)?)?;
            Ok(String::new())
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
