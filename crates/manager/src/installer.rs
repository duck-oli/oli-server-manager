//! What `tools/installer.iss` asks of the exe, so that where things are, which places
//! will do and what may be removed is decided in one place. No window is opened. The
//! exit code says how it went, and a file what to tell the user.
//!
//! - `--setup read <answer>` writes the folders in use, a line each: servers, Java, cache.
//! - `--setup check <answer> <program before> <program> <servers> <java> <cache>`
//! - `--setup write <answer> <program> <servers> <java> <cache>`
//! - `--remove-data check|now <answer> [downloads] [records]`

use std::{
    ffi::OsString,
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
    let args: Vec<OsString> = args.collect();
    let (first, rest) = args.split_first()?;
    let work = match first.to_str() {
        Some("--setup") => set_up,
        Some("--remove-data") => remove_data,
        _ => return None,
    };
    // Neither is ever to start the app instead.
    let Some((how, rest)) = rest.split_first() else {
        return Some(REFUSED);
    };
    let Some((file, rest)) = rest.split_first() else {
        return Some(REFUSED);
    };
    let how = how.to_string_lossy();
    let (code, said) = match Paths::detect().map_err(Stop::from) {
        Ok(base) => match work(&base, &how, rest) {
            Ok(said) => (DONE, said),
            Err(Stop::Refused(why)) => (REFUSED, why),
            Err(Stop::Left(what)) => (LEFT, what),
        },
        Err(Stop::Refused(why) | Stop::Left(why)) => (REFUSED, why),
    };
    // With the mark by which the installer knows UTF-8.
    let written = std::fs::write(file, format!("\u{feff}{said}"));
    Some(if written.is_err() && code == DONE && how == "read" {
        REFUSED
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
        ("read", []) => {
            let now = Spots::present(base);
            let lines = [now.servers, now.java, now.cache].map(|dir| dir.display().to_string());
            Ok(lines.join("\r\n"))
        }
        ("check", [before, program, rest @ ..]) => {
            let mut present = Spots::present(base);
            present.program = Some(before.clone());
            places::check(base, &present, &spots(program, rest)?)?;
            Ok(String::new())
        }
        ("write", [program, rest @ ..]) => {
            let _guard = alone(APP_ID)?;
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
    match single::acquire(app, || {}) {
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
    fn what_is_checked_and_shown_is_what_the_app_uses() {
        let root = tempfile::tempdir().unwrap();
        let base = base(root.path());
        let at = |name: &str| root.path().join(name).display().to_string();
        let first = set_up(&base, "read", &[]).unwrap();
        assert_eq!(first.lines().count(), 3);
        assert!(first.starts_with(&base.servers.display().to_string()));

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
