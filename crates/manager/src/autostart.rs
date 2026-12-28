//! Starting the app when Windows does: a value in the user's own `Run` key, which
//! needs no rights of an administrator. The app then starts without a window.

use std::{io, path::Path};

use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
        RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW,
        RegSetValueExW,
    },
};

use crate::win::wide;

/// Where Windows looks for what it starts for the user, below `HKEY_CURRENT_USER`.
pub const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "mc-server-manager";
/// Has the app start in the notification area, without a window.
pub const TRAY: &str = "--tray";
/// More than the longest path with the rest of the command, in letters.
const LONGEST: usize = 33_000;

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key is this value's own and closed only here.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn failed(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

impl Key {
    /// `None` if there is no such key.
    fn open(name: &str, access: u32) -> io::Result<Option<Key>> {
        let name = wide(name);
        let mut key = std::ptr::null_mut();
        // SAFETY: the name ends in a zero, and `key` outlives the call.
        let opened =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, access, &mut key) };
        match opened {
            ERROR_SUCCESS => Ok(Some(Key(key))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            code => Err(failed(code)),
        }
    }

    /// Opens the key, which is made if it is not there.
    fn make(name: &str) -> io::Result<Key> {
        let name = wide(name);
        let mut key = std::ptr::null_mut();
        // SAFETY: the name ends in a zero, `key` outlives the call, and nothing else
        // is asked for.
        let made = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                name.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            )
        };
        match made {
            ERROR_SUCCESS => Ok(Key(key)),
            code => Err(failed(code)),
        }
    }

    /// `None` if there is no such value, or it is no text.
    fn text(&self, value: &str) -> io::Result<Option<String>> {
        let value = wide(value);
        let mut text = vec![0u16; LONGEST];
        let mut size = size_of_val(text.as_slice()) as u32;
        // SAFETY: the name ends in a zero, and the text has the size that is given.
        // Windows ends it with a zero.
        let read = unsafe {
            RegGetValueW(
                self.0,
                std::ptr::null(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                text.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match read {
            ERROR_SUCCESS => {
                let length = text.iter().position(|unit| *unit == 0);
                Ok(Some(String::from_utf16_lossy(
                    &text[..length.unwrap_or(text.len())],
                )))
            }
            ERROR_FILE_NOT_FOUND => Ok(None),
            code => Err(failed(code)),
        }
    }

    fn set_text(&self, value: &str, text: &str) -> io::Result<()> {
        let (value, text) = (wide(value), wide(text));
        let size = size_of_val(text.as_slice()) as u32;
        // SAFETY: both end in a zero, and the size is that of the text with it.
        let written = unsafe {
            RegSetValueExW(
                self.0,
                value.as_ptr(),
                0,
                REG_SZ,
                text.as_ptr().cast(),
                size,
            )
        };
        match written {
            ERROR_SUCCESS => Ok(()),
            code => Err(failed(code)),
        }
    }

    /// One that is not there is no error.
    fn remove(&self, value: &str) -> io::Result<()> {
        let value = wide(value);
        // SAFETY: the name ends in a zero.
        match unsafe { RegDeleteValueW(self.0, value.as_ptr()) } {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            code => Err(failed(code)),
        }
    }
}

/// What Windows is to run.
fn command(exe: &Path) -> String {
    format!("\"{}\" {TRAY}", exe.display())
}

/// Whether what is written there is ours: the program it names has the file
/// name of `exe`, wherever it is. Another program can have taken the same name.
fn is_ours(written: &str, exe: &Path) -> bool {
    let program = match written.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => written.split(' ').next(),
    };
    let name = |path: &Path| Some(path.file_name()?.to_string_lossy().to_lowercase());
    let named = name(Path::new(program.unwrap_or_default()));
    named.is_some() && named == name(exe)
}

/// Whether the app starts with Windows, by the key `key` of the user. A value
/// that names another place is from where the app was before: it counts once it
/// is made to name `exe`. One of another program does not, and is left.
pub fn is_on(key: &str, exe: &Path) -> io::Result<bool> {
    is_on_mending(key, exe, || set(key, exe, true))
}

/// `mend` makes the value name `exe`.
fn is_on_mending(key: &str, exe: &Path, mend: impl FnOnce() -> io::Result<()>) -> io::Result<bool> {
    let Some(run) = Key::open(key, KEY_QUERY_VALUE)? else {
        return Ok(false);
    };
    let Some(written) = run.text(VALUE)? else {
        return Ok(false);
    };
    if written == command(exe) {
        return Ok(true);
    }
    if !is_ours(&written, exe) {
        return Ok(false);
    }
    let mended = mend();
    if mended.is_err() {
        // It would start nothing. It is asked again the next time.
        tracing::warn!("cannot tell Windows where the app is now");
    }
    Ok(mended.is_ok())
}

/// Has the app `exe` start with Windows, or not any more. A value of another
/// program that has the same name is neither written over nor removed.
pub fn set(key: &str, exe: &Path, on: bool) -> io::Result<()> {
    let run = Key::open(key, KEY_QUERY_VALUE)?;
    let written = run.map(|run| run.text(VALUE)).transpose()?.flatten();
    let is_theirs = written.is_some_and(|written| !is_ours(&written, exe));
    match (on, is_theirs) {
        (true, true) => Err(io::ErrorKind::AlreadyExists.into()),
        (true, false) => Key::make(key)?.set_text(VALUE, &command(exe)),
        (false, true) => Ok(()),
        (false, false) => match Key::open(key, KEY_SET_VALUE)? {
            Some(run) => run.remove(VALUE),
            None => Ok(()),
        },
    }
}

/// Whether the app was started to be in the notification area only.
pub fn in_tray(args: impl IntoIterator<Item = String>) -> bool {
    args.into_iter().any(|arg| arg == TRAY)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::System::Registry::RegDeleteTreeW;

    use super::*;

    /// A key of its own for one test, which goes with it.
    struct Place(String);

    impl Place {
        fn new() -> Place {
            // A count, not the time: two tests can begin in the same moment.
            static MADE: AtomicU32 = AtomicU32::new(0);
            Place(format!(
                r"Software\mc-server-manager-test-{}-{}",
                std::process::id(),
                MADE.fetch_add(1, Ordering::Relaxed)
            ))
        }

        fn is_there(&self) -> bool {
            Key::open(&self.0, KEY_QUERY_VALUE).unwrap().is_some()
        }

        fn written(&self) -> Option<String> {
            Key::open(&self.0, KEY_QUERY_VALUE)
                .unwrap()
                .and_then(|key| key.text(VALUE).unwrap())
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let name = wide(&self.0);
            // SAFETY: the name ends in a zero. The key is of this test only.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, name.as_ptr()) };
        }
    }

    #[test]
    fn autostart_is_written_mended_and_removed() {
        let place = Place::new();
        let (here, before) = (
            Path::new(r"D:\게임 폴더\app.exe"),
            Path::new(r"C:\old\app.exe"),
        );
        // Nothing is made by asking.
        assert!(!is_on(&place.0, here).unwrap());
        assert!(!place.is_there());
        set(&place.0, here, false).unwrap();
        assert!(!place.is_there());

        set(&place.0, before, true).unwrap();
        assert_eq!(
            place.written().as_deref(),
            Some(r#""C:\old\app.exe" --tray"#)
        );
        // The app was moved since: it still starts, from where it is now.
        assert!(is_on(&place.0, here).unwrap());
        assert_eq!(
            place.written().as_deref(),
            Some(r#""D:\게임 폴더\app.exe" --tray"#)
        );
        assert!(is_on(&place.0, here).unwrap());

        set(&place.0, here, false).unwrap();
        assert_eq!(place.written(), None);
        assert!(!is_on(&place.0, here).unwrap());
        set(&place.0, here, false).unwrap();

        let name = place.0.clone();
        drop(place);
        assert!(Key::open(&name, KEY_QUERY_VALUE).unwrap().is_none());
    }

    #[test]
    fn the_entry_goes_with_the_app() {
        let setup = include_str!("../../../tools/installer.iss");
        let line = format!(
            r#"Root: HKCU; Subkey: "{RUN}"; ValueName: "{VALUE}"; Flags: uninsdeletevalue dontcreatekey"#
        );
        assert!(setup.lines().any(|one| one == line));
    }

    #[test]
    fn an_entry_of_another_program_is_left_as_it_is() {
        let place = Place::new();
        let here = Path::new(r"D:\app\mc-server-manager.exe");
        // Something else took the same name.
        for theirs in [r#""C:\other\tool.exe" --go"#, r"C:\other\tool.exe"] {
            let write = Key::make(&place.0).unwrap();
            write.set_text(VALUE, theirs).unwrap();
            assert!(!is_on(&place.0, here).unwrap(), "it is not ours");
            assert_eq!(place.written().as_deref(), Some(theirs));
            assert!(set(&place.0, here, true).is_err(), "not written over");
            set(&place.0, here, false).unwrap();
            assert_eq!(place.written().as_deref(), Some(theirs), "not removed");
        }
    }

    #[test]
    fn an_entry_that_cannot_be_mended_does_not_count() {
        let place = Place::new();
        let (here, before) = (Path::new(r"D:\new\App.exe"), Path::new(r"C:\old\app.exe"));
        set(&place.0, before, true).unwrap();
        let refused = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(!is_on_mending(&place.0, here, refused).unwrap());
        // It is ours, by its file name: the next time it is mended.
        assert!(is_on(&place.0, here).unwrap());
        assert_eq!(
            place.written().as_deref(),
            Some(r#""D:\new\App.exe" --tray"#)
        );
    }

    #[test]
    fn tray_start_opens_no_window() {
        let args = |args: &[&str]| args.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert!(in_tray(args(&["--tray"])));
        assert!(in_tray(args(&["--updated", "7", "--tray"])));
        assert!(!in_tray(args(&[])));
        assert!(!in_tray(args(&["--demo", "tray"])));
        // What Windows is told to run asks for just that.
        let asked = command(Path::new(r"C:\a b\app.exe"));
        assert_eq!(asked, r#""C:\a b\app.exe" --tray"#);
        assert!(in_tray(asked.split(' ').skip(2).map(String::from)));
    }
}
