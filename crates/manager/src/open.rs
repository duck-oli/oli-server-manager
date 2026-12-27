//! Opening what is in a server's folder, with Explorer or the user's program for
//! text. Never a program from there, and nothing through a link.

use std::{
    fs::Metadata,
    io::ErrorKind,
    os::windows::{ffi::OsStrExt as _, fs::MetadataExt as _},
    path::{Path, PathBuf},
    ptr,
};

use windows_sys::Win32::{
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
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

/// Opens what `place` stands for in the server folder `dir`. Asks Windows, which
/// can take a while.
pub(crate) fn open(dir: &Path, place: &Place) -> Result<(), OpenError> {
    match target(dir, place)? {
        Target::Folder(path) => shell("explore", &path),
        Target::Text(path) => shell("open", &path),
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
            Ok(Target::Text(path))
        }
    }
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
