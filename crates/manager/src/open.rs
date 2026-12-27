//! Opening what is in a server's folder, with Explorer or the user's own
//! program for that kind of file. Never something that would run, and nothing
//! through a link.

use std::{
    fs::Metadata,
    io::ErrorKind,
    os::windows::{ffi::OsStrExt as _, fs::MetadataExt as _},
    path::{Path, PathBuf},
    ptr,
};

use mcsm_core::files::RelPath;
use windows_sys::Win32::{
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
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

/// The kinds of file Windows, or what is commonly installed, starts as a
/// program or lets change the PC when it is opened.
const RUNS: &[&str] = &[
    "ade",
    "adp",
    "app",
    "appinstaller",
    "application",
    "appref-ms",
    "appx",
    "appxbundle",
    "asp",
    "bas",
    "bat",
    "bgi",
    "cer",
    "chm",
    "cmd",
    "cnt",
    "com",
    "cpl",
    "crt",
    "csh",
    "der",
    "diagcab",
    "diagcfg",
    "diagpkg",
    "exe",
    "fxp",
    "gadget",
    "grp",
    "hlp",
    "hpj",
    "hta",
    "htc",
    "img",
    "inf",
    "ins",
    "iso",
    "isp",
    "its",
    "jar",
    "jnlp",
    "js",
    "jse",
    "ksh",
    "library-ms",
    "lnk",
    "mad",
    "maf",
    "mag",
    "mam",
    "maq",
    "mar",
    "mas",
    "mat",
    "mau",
    "mav",
    "maw",
    "mcf",
    "mda",
    "mdb",
    "mde",
    "mdt",
    "mdw",
    "mdz",
    "msc",
    "msh",
    "msh1",
    "msh1xml",
    "msh2",
    "msh2xml",
    "mshxml",
    "msi",
    "msix",
    "msixbundle",
    "msp",
    "mst",
    "msu",
    "ocx",
    "ops",
    "osd",
    "pcd",
    "pif",
    "pl",
    "plg",
    "prf",
    "prg",
    "printerexport",
    "ps1",
    "ps1xml",
    "ps2",
    "ps2xml",
    "psc1",
    "psc2",
    "psd1",
    "psdm1",
    "psm1",
    "pssc",
    "pst",
    "py",
    "pyc",
    "pyo",
    "pyw",
    "pyz",
    "pyzw",
    "rb",
    "reg",
    "scf",
    "scr",
    "sct",
    "search-ms",
    "searchconnector-ms",
    "settingcontent-ms",
    "sh",
    "shb",
    "shs",
    "theme",
    "themepack",
    "tmp",
    "url",
    "vb",
    "vbe",
    "vbp",
    "vbs",
    "vhd",
    "vhdx",
    "vsmacros",
    "vsw",
    "webpnp",
    "website",
    "ws",
    "wsc",
    "wsf",
    "wsh",
    "xbap",
    "xll",
    "xnk",
];

/// Whether opening a file of this name may run something. Such a file is only
/// ever shown in Explorer.
pub(crate) fn runs(name: &str) -> bool {
    // Without an extension, or with one it does not take for one, Windows looks
    // for a program of the name, such as `start.exe` for `start`.
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return true;
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if stem.is_empty() || extension.is_empty() || !extension.chars().all(plain) {
        return true;
    }
    if RUNS.contains(&extension.to_ascii_lowercase().as_str()) {
        return true;
    }
    // And what this PC itself holds to be a risk.
    let extension = crate::win::wide(&format!(".{extension}"));
    // SAFETY: the string ends in a zero and outlives the call.
    unsafe { AssocIsDangerous(extension.as_ptr()) != 0 }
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
    /// A file that opening would run.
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

/// Opens what `place` stands for in the server folder `dir`. Asks Windows, which
/// can take a while.
pub(crate) fn open(dir: &Path, place: &Place) -> Result<(), OpenError> {
    match target(dir, place)? {
        Target::Folder(path) => shell("explore", &path),
        Target::Program(path) => shell("open", &path),
        Target::Select(path) => select(&path),
    }
}

fn target(dir: &Path, place: &Place) -> Result<Target, OpenError> {
    match place {
        Place::Logs => folder(dir.join("logs")).map(Target::Folder),
        Place::CrashReports => folder(dir.join("crash-reports")).map(Target::Folder),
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
            let path = folder(dir.join("crash-reports"))?.join(name);
            if !entry(&path)?.is_file() {
                return Err(OpenError::Gone);
            }
            Ok(Target::Program(path))
        }
        Place::Folder(at) => {
            let path = below(dir, at.as_str())?;
            let mut path = path.into_os_string();
            path.push("\\");
            Ok(Target::Folder(path.into()))
        }
        Place::Show(at) => {
            let path = holding(dir, at)?.join(at.name());
            // A link is shown itself.
            match entry(&path) {
                Ok(_) | Err(OpenError::Link) => Ok(Target::Select(path)),
                Err(error) => Err(error),
            }
        }
        Place::File(at) => {
            let path = holding(dir, at)?.join(at.name());
            if !entry(&path)?.is_file() {
                return Err(OpenError::Gone);
            }
            if runs(at.name()) {
                return Err(OpenError::Runs);
            }
            Ok(Target::Program(path))
        }
    }
}

/// The folder `folders` of the server folder `dir`, each of them a folder and
/// no link. The server folder itself may lie behind one.
fn below(dir: &Path, folders: &str) -> Result<PathBuf, OpenError> {
    let mut path = dir.to_path_buf();
    for part in folders.split('/').filter(|part| !part.is_empty()) {
        path.push(part);
        if !entry(&path)?.is_dir() {
            return Err(OpenError::Gone);
        }
    }
    Ok(path)
}

/// The folder that holds `at`, checked in the same way.
fn holding(dir: &Path, at: &RelPath) -> Result<PathBuf, OpenError> {
    let parent = at.parent().ok_or(OpenError::Gone)?;
    below(dir, parent.as_str())
}

/// What stands at `path`, if it is not a link.
fn entry(path: &Path) -> Result<Metadata, OpenError> {
    let found = std::fs::symlink_metadata(path).map_err(|error| match error.kind() {
        ErrorKind::NotFound => OpenError::Gone,
        _ => OpenError::Failed,
    })?;
    if found.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(OpenError::Link);
    }
    Ok(found)
}

/// The folder at `path`, with a separator at its end. Without one Windows takes
/// a program of the same name beside it, such as `logs.exe`, for what is meant.
fn folder(path: PathBuf) -> Result<PathBuf, OpenError> {
    if !entry(&path)?.is_dir() {
        return Err(OpenError::Gone);
    }
    let mut path = path.into_os_string();
    path.push("\\");
    Ok(path.into())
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

    fn folder(dir: &Path, place: &Place) -> PathBuf {
        match target(dir, place) {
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
        assert_eq!(target(dir, &Place::Logs), Err(OpenError::Gone));
        std::fs::create_dir(dir.join("logs")).unwrap();
        // A program beside it that Windows would take for the folder's name.
        std::fs::write(dir.join("logs.exe"), "").unwrap();
        let path = folder(dir, &Place::Logs);
        assert!(
            path.as_os_str().to_string_lossy().ends_with('\\'),
            "{path:?}"
        );
        assert_eq!(path, dir.join("logs"));

        assert_eq!(target(dir, &Place::CrashReports), Err(OpenError::Gone));
        std::fs::write(dir.join("crash-reports"), "").unwrap();
        assert_eq!(target(dir, &Place::CrashReports), Err(OpenError::Gone));
    }

    #[test]
    fn only_a_text_report_of_the_server_is_opened() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("server");
        let reports = dir.join("crash-reports");
        std::fs::create_dir_all(&reports).unwrap();
        let report = |path: PathBuf| target(&dir, &Place::CrashReport(path));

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
    fn what_windows_would_run_is_known_by_its_name() {
        for name in [
            "a.exe",
            "a.BAT",
            "a.cmd",
            "a.ps1",
            "a.vbs",
            "a.lnk",
            "a.jar",
            "a.com",
            "a.scr",
            "a.msi",
            "a.js",
            "a.wsf",
            "a.hta",
            "a.reg",
            "a.url",
            "a.pif",
            "a.cpl",
            "a.msc",
            "a.py",
            "a.application",
            "a.appref-ms",
            "a.settingcontent-ms",
            "a.txt.exe",
            // Without an extension Windows looks for a program of this name,
            // and it takes one with a space for none.
            "start",
            "a.",
            ".profile",
            "a. txt",
            "a.tx t",
        ] {
            assert!(runs(name), "{name}");
        }
        for name in [
            "a.txt",
            "a.zip",
            "a.PNG",
            "level.dat",
            "server.properties",
            "r.0.0.mca",
        ] {
            assert!(!runs(name), "{name}");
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
            folder(dir, &Place::Folder(at("plugins/Essentials"))),
            inside
        );
        assert_eq!(folder(dir, &Place::Folder(RelPath::root())), dir);
        assert_eq!(
            target(dir, &Place::Show(at("plugins/a.jar"))),
            Ok(Target::Select(dir.join("plugins").join("a.jar")))
        );
        assert_eq!(
            target(dir, &Place::File(at("plugins/a.zip"))),
            Ok(Target::Program(dir.join("plugins").join("a.zip")))
        );
        // What runs is never handed to Windows to open.
        assert_eq!(
            target(dir, &Place::File(at("plugins/a.jar"))),
            Err(OpenError::Runs)
        );
        for gone in [Place::Show(at("no.txt")), Place::File(at("no.txt"))] {
            assert_eq!(target(dir, &gone), Err(OpenError::Gone), "{gone:?}");
        }
        // A folder is no file.
        assert_eq!(
            target(dir, &Place::File(at("plugins/Essentials"))),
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
            assert_eq!(target(&dir, &place), Err(OpenError::Link), "{place:?}");
        }
        // The link itself is there to be shown.
        assert_eq!(
            target(&dir, &Place::Show(at("maps"))),
            Ok(Target::Select(dir.join("maps")))
        );
        std::fs::remove_dir(dir.join("maps")).unwrap();
        assert!(outside.join("a.zip").is_file());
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
        assert_eq!(target(&dir, &Place::Logs), Err(OpenError::Link));
        assert_eq!(target(&dir, &Place::CrashReports), Err(OpenError::Link));
        let report = Place::CrashReport(dir.join("crash-reports").join("crash.txt"));
        assert_eq!(target(&dir, &report), Err(OpenError::Link));
        // The links go, not what they lead to.
        for link in ["logs", "crash-reports"] {
            std::fs::remove_dir(dir.join(link)).unwrap();
        }
        assert!(outside.join("crash.txt").is_file());
    }
}
