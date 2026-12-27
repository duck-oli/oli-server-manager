//! Opening what is in a server's folder, with Explorer or the user's own
//! program for that kind of file. Such a program only gets what is known to hold
//! data, and nothing is opened through a link.

use std::{
    fs::{File, Metadata},
    io::ErrorKind,
    os::windows::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    ptr,
};

use mcsm_core::{
    Error,
    files::{RelPath, pin},
};
use windows_sys::Win32::{
    System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    },
    UI::{
        Shell::{
            AssocIsDangerous, ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

/// The kinds of file that only hold data: what Windows' own program for them is
/// given. Everything else is shown in Explorer, for what opening it does is not
/// known.
const DATA: &[&str] = &[
    // Pictures. Not `svg`, which can hold a script.
    "avif",
    "bmp",
    "gif",
    "heic",
    "ico",
    "jpeg",
    "jpg",
    "png",
    "tif",
    "tiff",
    "webp",
    // Sound and video.
    "aac",
    "flac",
    "m4a",
    "mid",
    "mp3",
    "ogg",
    "opus",
    "wav",
    "wma",
    "avi",
    "m4v",
    "mkv",
    "mov",
    "mp4",
    "webm",
    "wmv",
    // Archives that are no program themselves.
    "7z",
    "bz2",
    "gz",
    "rar",
    "tar",
    "tgz",
    "xz",
    "zip",
    "zst",
    // Documents that hold no macros.
    "docx",
    "odp",
    "ods",
    "odt",
    "pdf",
    "pptx",
    "xlsx",
    // Text, for what the editor does not take.
    "cfg",
    "conf",
    "ini",
    "json",
    "log",
    "md",
    "properties",
    "toml",
    "txt",
    "yaml",
    "yml",
    // What a Minecraft server keeps.
    "dat",
    "dat_old",
    "db",
    "litematic",
    "mca",
    "mcmeta",
    "mcr",
    "nbt",
    "schem",
    "schematic",
    "sqlite",
];

/// Whether a file of this name only holds data. Any other is only ever shown
/// in Explorer.
pub(crate) fn holds_data(name: &str) -> bool {
    // Without an extension, or with one it does not take for one, Windows looks
    // for a program of the name, such as `start.exe` for `start`.
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || !DATA.contains(&extension.to_ascii_lowercase().as_str()) {
        return false;
    }
    // A second look: what this PC itself holds to be a risk.
    let extension = crate::win::wide(&format!(".{extension}"));
    // SAFETY: the string ends in a zero and outlives the call.
    unsafe { AssocIsDangerous(extension.as_ptr()) == 0 }
}

/// What of a server's folder is to be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Logs,
    CrashReports,
    /// A report as the run that crashed named it.
    CrashReport(PathBuf),
    /// A folder of the server.
    Folder(RelPath),
    /// An entry, selected in its folder by Explorer.
    Show(RelPath),
    /// A file, for the user's own program of its kind.
    File(RelPath),
}

/// Why it was not opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    Gone,
    /// A link or another reparse point stands where it should be.
    Link,
    /// Not a report that is a text file.
    NotText,
    /// A file that opening might run.
    Runs,
    Failed,
}

/// What is to be opened, once it is known to be what it should be.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    Folder(PathBuf),
    /// A file for the program Windows has for its kind.
    Program(PathBuf),
    Select(PathBuf),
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
    // Held until Windows has the request: after it only Explorer and a program
    // for a kind of file that does not run come.
    let held = target(dir, place)?;
    match &held.target {
        Target::Folder(path) => shell("explore", path),
        Target::Program(path) => shell("open", path),
        Target::Select(path) => select(path),
    }
}

fn target(dir: &Path, place: &Place) -> Result<Held, OpenError> {
    let mut pinned = vec![folder(dir)?];
    let mut inside = |path: PathBuf| {
        pinned.push(folder(&path)?);
        Ok::<_, OpenError>(path)
    };
    let (target, file) = match place {
        Place::Logs => (as_folder(inside(dir.join("logs"))?), None),
        Place::CrashReports => (as_folder(inside(dir.join("crash-reports"))?), None),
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
            let path = inside(dir.join("crash-reports"))?.join(name);
            let file = plain_file(&path)?;
            (Target::Program(path), Some(file))
        }
        Place::Folder(at) => (as_folder(inside(below(dir, at))?), None),
        Place::Show(at) => {
            let path = inside(holding(dir, at)?)?.join(at.name());
            // A link is shown itself.
            match std::fs::symlink_metadata(&path) {
                Ok(_) => (Target::Select(path), None),
                Err(error) if error.kind() == ErrorKind::NotFound => return Err(OpenError::Gone),
                Err(_) => return Err(OpenError::Failed),
            }
        }
        Place::File(at) => {
            let path = inside(holding(dir, at)?)?.join(at.name());
            let file = plain_file(&path)?;
            if !holds_data(at.name()) {
                return Err(OpenError::Runs);
            }
            (Target::Program(path), Some(file))
        }
    };
    pinned.extend(file);
    Ok(Held {
        target,
        _pinned: pinned,
    })
}

/// The folder at `path`, with a separator at its end. Without one Windows takes
/// a program of the same name beside it, such as `logs.exe`, for what is meant.
fn as_folder(path: PathBuf) -> Target {
    let mut path = path.into_os_string();
    path.push("\\");
    Target::Folder(path.into())
}

/// Where `at` is in the server folder `dir`.
fn below(dir: &Path, at: &RelPath) -> PathBuf {
    let mut path = dir.to_path_buf();
    path.extend(at.as_str().split('/').filter(|part| !part.is_empty()));
    path
}

/// The folder that holds `at`.
fn holding(dir: &Path, at: &RelPath) -> Result<PathBuf, OpenError> {
    let parent = at.parent().ok_or(OpenError::Gone)?;
    Ok(below(dir, &parent))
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

/// As [`pinned_at`], for a file.
fn plain_file(path: &Path) -> Result<File, OpenError> {
    let (file, meta) = pinned_at(path)?;
    if !meta.is_file() {
        return Err(OpenError::Gone);
    }
    Ok(file)
}

/// Opens the folder of `path` in Explorer, with it selected.
fn select(path: &Path) -> Result<(), OpenError> {
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    with_com(|| {
        // SAFETY: the string ends in a zero and outlives the call, and the list
        // made of it is freed once, after its one use.
        unsafe {
            let list = ILCreateFromPathW(path.as_ptr());
            if list.is_null() {
                return Err(OpenError::Failed);
            }
            let done = SHOpenFolderAndSelectItems(list, 0, ptr::null(), 0);
            ILFree(list);
            if done >= 0 {
                Ok(())
            } else {
                Err(OpenError::Failed)
            }
        }
    })
}

/// Runs `work` with COM, which what the shell hands a file to can ask for, and
/// leaves it as it was found.
fn with_com<T>(work: impl FnOnce() -> T) -> T {
    // SAFETY: each start that worked is ended once, on the same thread.
    unsafe {
        let com = CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let done = work();
        if com >= 0 {
            CoUninitialize();
        }
        done
    }
}

fn shell(verb: &str, path: &Path) -> Result<(), OpenError> {
    let verb: Vec<u16> = verb.encode_utf16().chain([0]).collect();
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both strings end in a zero and outlive the call.
    let started = with_com(|| unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    });
    // Above 32 is what worked, for reasons of history.
    if started as usize > 32 {
        Ok(())
    } else {
        Err(OpenError::Failed)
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
        assert_eq!(report(text.clone()), Ok(Target::Program(text.clone())));
        // Only its name counts: it is looked for in this server's folder.
        let elsewhere = temp.path().join("crash-1.TXT");
        assert_eq!(report(elsewhere), Ok(Target::Program(text.clone())));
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

    fn at(path: &str) -> RelPath {
        RelPath::parse(path).unwrap()
    }

    #[test]
    fn only_kinds_that_hold_data_go_to_windows() {
        for name in [
            "a.png",
            "a.JPG",
            "a.gif",
            "a.webp",
            "a.mp3",
            "a.ogg",
            "a.wav",
            "a.mp4",
            "a.mkv",
            "a.pdf",
            "a.zip",
            "a.7z",
            "a.gz",
            "a.docx",
            "a.xlsx",
            "a.pptx",
            "a.odt",
            "latest.log",
            "a.txt",
            "config.yml",
            "r.0.0.mca",
            "level.dat",
            "a.nbt",
            "a.schem",
            "a.litematic",
            "a.db",
        ] {
            assert!(holds_data(name), "{name}");
        }
        for name in [
            // What runs.
            "a.exe",
            "a.BAT",
            "a.jar",
            "a.msi",
            "a.ps1",
            "a.lnk",
            "a.py",
            "a.txt.exe",
            // What can carry something that runs.
            "a.svg",
            "a.html",
            "a.docm",
            "a.xlsm",
            "a.doc",
            "a.xls",
            "a.apk",
            "a.war",
            "a.iso",
            // What nothing is known of.
            "a.xyz",
            "a.mcpack",
            "start",
            "a.",
            ".png",
            "a. txt",
            "a.tx t",
            "a.png ",
        ] {
            assert!(!holds_data(name), "{name}");
        }
    }

    #[test]
    fn folders_and_files_of_the_server_are_opened_and_shown() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::create_dir_all(dir.join("plugins").join("Essentials")).unwrap();
        std::fs::write(dir.join("plugins").join("a.zip"), "x").unwrap();
        std::fs::write(dir.join("plugins").join("a.jar"), "x").unwrap();

        let inside = dir.join("plugins").join("Essentials");
        assert_eq!(
            folder_of(dir, &Place::Folder(at("plugins/Essentials"))),
            inside
        );
        assert_eq!(folder_of(dir, &Place::Folder(RelPath::root())), dir);
        assert_eq!(
            opened(dir, &Place::Show(at("plugins/a.jar"))),
            Ok(Target::Select(dir.join("plugins").join("a.jar")))
        );
        assert_eq!(
            opened(dir, &Place::File(at("plugins/a.zip"))),
            Ok(Target::Program(dir.join("plugins").join("a.zip")))
        );
        // What runs is never handed to Windows to open.
        assert_eq!(
            opened(dir, &Place::File(at("plugins/a.jar"))),
            Err(OpenError::Runs)
        );
        for gone in [Place::Show(at("no.txt")), Place::File(at("no.txt"))] {
            assert_eq!(opened(dir, &gone), Err(OpenError::Gone), "{gone:?}");
        }
        // A folder is no file.
        assert_eq!(
            opened(dir, &Place::File(at("plugins/Essentials"))),
            Err(OpenError::Gone)
        );
    }

    #[test]
    fn nothing_is_opened_through_a_link() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("server");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("a.zip"), "x").unwrap();
        junction(&dir.join("maps"), &outside);
        for place in [
            Place::Folder(at("maps")),
            Place::File(at("maps/a.zip")),
            Place::Show(at("maps/a.zip")),
        ] {
            assert_eq!(opened(&dir, &place), Err(OpenError::Link), "{place:?}");
        }
        // The link itself is there to be shown.
        assert_eq!(
            opened(&dir, &Place::Show(at("maps"))),
            Ok(Target::Select(dir.join("maps")))
        );
        std::fs::remove_dir(dir.join("maps")).unwrap();
        assert!(outside.join("a.zip").is_file());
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
