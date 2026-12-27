//! Opening what is in a server's folder, with Explorer or the user's program for
//! text. Never a program from there, and nothing through a link.

use std::{
    fs::{File, Metadata},
    io::ErrorKind,
    os::windows::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    ptr,
};

use mcsm_core::{Error, files::pin};
use windows_sys::Win32::{
    System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    },
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

/// What of a server's folder is to be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Logs,
    CrashReports,
    /// A report as the run that crashed named it.
    CrashReport(PathBuf),
}

/// Why it was not opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    Gone,
    /// A link or another reparse point stands where it should be.
    Link,
    /// Not a report that is a text file.
    NotText,
    Failed,
}

/// What is to be opened, once it is known to be what it should be.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    Folder(PathBuf),
    Text(PathBuf),
}

/// A target with the handles that keep it, and the server folder, in place.
#[derive(Debug)]
struct Held {
    target: Target,
    _pinned: Vec<File>,
}

/// Opens what `place` stands for in the server folder `dir`, a resolved path.
/// Asks Windows, which can take a while.
pub(crate) fn open(dir: &Path, place: &Place) -> Result<(), OpenError> {
    // Held until Windows has the request: after it only Explorer and a program for plain text come.
    let held = target(dir, place)?;
    match &held.target {
        Target::Folder(path) => shell("explore", path),
        Target::Text(path) => shell("open", path),
    }
}

fn target(dir: &Path, place: &Place) -> Result<Held, OpenError> {
    let (name, report) = match place {
        Place::Logs => ("logs", None),
        Place::CrashReports => ("crash-reports", None),
        Place::CrashReport(report) => {
            // Only the name counts, and only one of a text file.
            let name = report.file_name().and_then(|name| name.to_str());
            let name = name
                .filter(|name| !name.contains(':'))
                .filter(|name| {
                    let extension = Path::new(name).extension();
                    extension.is_some_and(|extension| extension.eq_ignore_ascii_case("txt"))
                })
                .ok_or(OpenError::NotText)?;
            ("crash-reports", Some(name))
        }
    };
    let server = folder(dir)?;
    let path = dir.join(name);
    let inside = folder(&path)?;
    let mut pinned = vec![server, inside];
    let target = match report {
        None => {
            // Without a separator at its end Windows takes a program of the same
            // name beside it, such as `logs.exe`, for what is meant.
            let mut path = path.into_os_string();
            path.push("\\");
            Target::Folder(path.into())
        }
        Some(report) => {
            let path = path.join(report);
            let (file, meta) = pinned_at(&path)?;
            if !meta.is_file() {
                return Err(OpenError::Gone);
            }
            pinned.push(file);
            Target::Text(path)
        }
    };
    Ok(Held {
        target,
        _pinned: pinned,
    })
}

/// Holds what stands at `path`, if no link is there or on the way.
fn pinned_at(path: &Path) -> Result<(File, Metadata), OpenError> {
    let file = pin(path).map_err(|error| match error {
        Error::Link { .. } => OpenError::Link,
        Error::Io { source, .. } if source.kind() == ErrorKind::NotFound => OpenError::Gone,
        _ => OpenError::Failed,
    })?;
    let meta = file.metadata().map_err(|_| OpenError::Failed)?;
    Ok((file, meta))
}

/// As [`pinned_at`], for a folder.
fn folder(path: &Path) -> Result<File, OpenError> {
    let (file, meta) = pinned_at(path)?;
    if !meta.is_dir() {
        return Err(OpenError::Gone);
    }
    Ok(file)
}

fn shell(verb: &str, path: &Path) -> Result<(), OpenError> {
    let verb: Vec<u16> = verb.encode_utf16().chain([0]).collect();
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: COM is left as it was found, and both strings end in a zero and
    // outlive the call.
    unsafe {
        // What the shell hands the file to can ask for COM.
        let com = CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let started = ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
        if com >= 0 {
            CoUninitialize();
        }
        // Above 32 is what worked, for reasons of history.
        if started as usize > 32 {
            Ok(())
        } else {
            Err(OpenError::Failed)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn opened(dir: &Path, place: &Place) -> Result<Target, OpenError> {
        target(dir, place).map(|held| held.target)
    }

    fn folder_of(dir: &Path, place: &Place) -> PathBuf {
        match opened(dir, place) {
            Ok(Target::Folder(path)) => path,
            other => panic!("{other:?}"),
        }
    }

    /// A junction, which needs no right that a link to a folder needs.
    fn junction(at: &Path, to: &Path) {
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(at)
            .arg(to)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn the_folders_of_the_server_are_opened_as_folders() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        assert_eq!(opened(dir, &Place::Logs), Err(OpenError::Gone));
        std::fs::create_dir(dir.join("logs")).unwrap();
        // A program beside it that Windows would take for the folder's name.
        std::fs::write(dir.join("logs.exe"), "").unwrap();
        let path = folder_of(dir, &Place::Logs);
        assert!(
            path.as_os_str().to_string_lossy().ends_with('\\'),
            "{path:?}"
        );
        assert_eq!(path, dir.join("logs"));

        assert_eq!(opened(dir, &Place::CrashReports), Err(OpenError::Gone));
        std::fs::write(dir.join("crash-reports"), "").unwrap();
        assert_eq!(opened(dir, &Place::CrashReports), Err(OpenError::Gone));
    }

    #[test]
    fn only_a_text_report_of_the_server_is_opened() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("server");
        let reports = dir.join("crash-reports");
        std::fs::create_dir_all(&reports).unwrap();
        let report = |path: PathBuf| opened(&dir, &Place::CrashReport(path));

        let text = reports.join("crash-1.TXT");
        std::fs::write(&text, "x").unwrap();
        assert_eq!(report(text.clone()), Ok(Target::Text(text.clone())));
        // Only its name counts: it is looked for in this server's folder.
        let elsewhere = temp.path().join("crash-1.TXT");
        assert_eq!(report(elsewhere), Ok(Target::Text(text.clone())));
        assert_eq!(report(reports.join("gone.txt")), Err(OpenError::Gone));

        for name in ["run.exe", "run.bat", "report", "report.txt.exe"] {
            let path = reports.join(name);
            std::fs::write(&path, "x").unwrap();
            assert_eq!(report(path), Err(OpenError::NotText), "{name}");
        }
        std::fs::create_dir(reports.join("folder.txt")).unwrap();
        assert_eq!(report(reports.join("folder.txt")), Err(OpenError::Gone));
        assert_eq!(report(PathBuf::from("..")), Err(OpenError::NotText));
    }

    #[test]
    fn a_server_folder_reached_through_a_link_is_not_opened() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let real = root.join("real").join("server");
        std::fs::create_dir_all(real.join("logs")).unwrap();
        std::fs::create_dir_all(real.join("crash-reports")).unwrap();
        std::fs::write(real.join("crash-reports").join("a.txt"), "x").unwrap();
        // `mklink` takes no `\\?\` path.
        let plain = temp.path();
        // The server folder is a link, or a folder above it is one.
        junction(&plain.join("server"), &plain.join("real").join("server"));
        junction(&plain.join("above"), &plain.join("real"));
        for dir in [root.join("server"), root.join("above").join("server")] {
            let report = Place::CrashReport(dir.join("crash-reports").join("a.txt"));
            for place in [Place::Logs, Place::CrashReports, report] {
                assert_eq!(
                    target(&dir, &place).map(|_| ()),
                    Err(OpenError::Link),
                    "{dir:?} {place:?}"
                );
            }
        }
        for link in ["server", "above"] {
            std::fs::remove_dir(plain.join(link)).unwrap();
        }
    }

    #[test]
    fn what_is_opened_stays_in_place_until_windows_has_it() {
        let temp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(temp.path()).unwrap().join("server");
        let reports = dir.join("crash-reports");
        std::fs::create_dir_all(&reports).unwrap();
        let report = reports.join("a.txt");
        std::fs::write(&report, "x").unwrap();
        let moved = dir.with_file_name("moved");

        let held = target(&dir, &Place::CrashReport(report.clone())).unwrap();
        assert!(std::fs::remove_file(&report).is_err());
        assert!(std::fs::rename(&report, reports.join("b.txt")).is_err());
        assert!(std::fs::rename(&dir, &moved).is_err());
        // It can be read, as the program for text does.
        assert_eq!(std::fs::read_to_string(&report).unwrap(), "x");
        drop(held);
        std::fs::rename(&dir, &moved).unwrap();
    }

    #[test]
    fn a_link_that_differs_only_in_case_is_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        // A folder in which `A` and `a` are two names. It is a property of this
        // folder alone, and goes with it.
        let base = temp.path().join("base");
        std::fs::create_dir(&base).unwrap();
        let told = Command::new("fsutil")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&base)
            .arg("enable")
            .output();
        if !told.as_ref().is_ok_and(|output| output.status.success()) {
            eprintln!("skipping case-only junction test: cannot enable case sensitivity: {told:?}");
            return;
        }
        std::fs::create_dir_all(base.join("A").join("server").join("logs")).unwrap();
        junction(&base.join("a"), &base.join("A"));

        let dir = root.join("base").join("a").join("server");
        assert_eq!(opened(&dir, &Place::Logs), Err(OpenError::Link), "{dir:?}");
        std::fs::remove_dir(base.join("a")).unwrap();
    }

    #[test]
    fn names_written_in_another_case_are_the_same() {
        let temp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(temp.path()).unwrap();
        std::fs::create_dir(dir.join("Logs")).unwrap();
        assert!(target(&dir, &Place::Logs).is_ok());
    }

    #[test]
    fn a_link_in_the_place_of_a_folder_is_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("server");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("crash.txt"), "x").unwrap();
        junction(&dir.join("logs"), &outside);
        junction(&dir.join("crash-reports"), &outside);
        assert_eq!(opened(&dir, &Place::Logs), Err(OpenError::Link));
        assert_eq!(opened(&dir, &Place::CrashReports), Err(OpenError::Link));
        let report = Place::CrashReport(dir.join("crash-reports").join("crash.txt"));
        assert_eq!(opened(&dir, &report), Err(OpenError::Link));
        // The links go, not what they lead to.
        for link in ["logs", "crash-reports"] {
            std::fs::remove_dir(dir.join(link)).unwrap();
        }
        assert!(outside.join("crash.txt").is_file());
    }
}
