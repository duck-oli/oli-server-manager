//! What Windows' list of apps says of this one, if the installer put it there. A new
//! version of the app takes the place of the exe without the installer.
//!
//! Each app of this repository is told of in the same way.

use std::path::{Path, PathBuf};

use windows_sys::Win32::{
    Foundation::ERROR_SUCCESS,
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_ENUMERATE_SUB_KEYS, KEY_READ, KEY_SET_VALUE, REG_SZ,
        RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    },
};

use crate::update::Version;

/// `text` as Windows wants it, with its closing zero.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

const APPS: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
/// What the installer names as the picture of the app: this very exe.
const ICON: &str = "DisplayIcon";
const VERSION: &str = "DisplayVersion";
/// What the installer names as the one folder it was given.
const ONE_FOLDER: &str = "OneFolder";
/// The folder of the program in the one folder.
const PROGRAM: &str = "app";

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key is this value's own and closed only here.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

impl Key {
    fn open(above: HKEY, name: &str, access: u32) -> Option<Key> {
        let name = wide(name);
        let mut key = std::ptr::null_mut();
        // SAFETY: the name ends in a zero, and `key` outlives the call.
        let opened = unsafe { RegOpenKeyExW(above, name.as_ptr(), 0, access, &mut key) };
        (opened == ERROR_SUCCESS).then_some(Key(key))
    }

    fn names(&self) -> Vec<String> {
        (0..)
            .map_while(|at| {
                // No key has a longer name.
                let mut name = [0u16; 256];
                let mut length = name.len() as u32;
                // SAFETY: the name has the length that is given, and nothing else is
                // asked for.
                let found = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        at,
                        name.as_mut_ptr(),
                        &mut length,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                (found == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&name[..length as usize]))
            })
            .collect()
    }

    fn text(&self, value: &str) -> Option<String> {
        let value = wide(value);
        let mut text = vec![0u16; 1024];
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
        let length = text.iter().position(|unit| *unit == 0)?;
        (read == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..length]))
    }

    fn set_text(&self, value: &str, text: &str) -> bool {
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
        written == ERROR_SUCCESS
    }
}

/// The one folder that the installer was given for the app that runs from `exe`: the
/// program is in `app` in it, and all that is large beside that. `None` for an exe that
/// was not installed so. Only the user and administrators write to the list.
pub fn one_folder(exe: &Path) -> Option<PathBuf> {
    one_folder_in(HKEY_CURRENT_USER, APPS, exe)
}

fn one_folder_in(root: HKEY, apps: &str, exe: &Path) -> Option<PathBuf> {
    let all = Key::open(root, apps, KEY_READ | KEY_ENUMERATE_SUB_KEYS)?;
    let plain = |path: &Path| path.to_string_lossy().to_lowercase();
    let running = plain(exe);
    all.names().into_iter().find_map(|name| {
        let app = Key::open(all.0, &name, KEY_READ)?;
        if app.text(ICON)?.to_lowercase() != running {
            return None;
        }
        let one = PathBuf::from(app.text(ONE_FOLDER)?);
        // Only where the exe is the program of that folder: an entry that names
        // another one says nothing of this exe.
        let program = one.join(PROGRAM).join(exe.file_name()?);
        (one.is_absolute() && plain(&program) == running).then_some(one)
    })
}

/// Has the list say the version of `exe`, which is the one that runs, of an app
/// whose version is `version`. Does nothing if this one was not installed.
pub fn note_version(exe: &Path, version: Version) {
    note_in(HKEY_CURRENT_USER, APPS, exe, &version.to_string());
}

fn note_in(root: HKEY, apps: &str, exe: &Path, version: &str) {
    let Some(all) = Key::open(root, apps, KEY_READ | KEY_ENUMERATE_SUB_KEYS) else {
        return;
    };
    let exe = exe.to_string_lossy().to_lowercase();
    for name in all.names() {
        let Some(app) = Key::open(all.0, &name, KEY_READ) else {
            continue;
        };
        let ours = app
            .text(ICON)
            .is_some_and(|icon| icon.to_lowercase() == exe);
        if !ours || app.text(VERSION).is_none_or(|said| said == version) {
            continue;
        }
        let written = Key::open(all.0, &name, KEY_SET_VALUE)
            .is_some_and(|app| app.set_text(VERSION, version));
        if !written {
            tracing::warn!("cannot tell Windows the version of the app");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Registry::{RegCreateKeyW, RegDeleteTreeW};

    fn make(path: &str) -> Key {
        let name = wide(path);
        let mut key = std::ptr::null_mut();
        // SAFETY: the name ends in a zero, and `key` outlives the call.
        let made = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, name.as_ptr(), &mut key) };
        assert_eq!(made, ERROR_SUCCESS);
        Key(key)
    }

    #[test]
    fn only_the_entry_of_this_exe_gets_the_version() {
        let root = format!(r"Software\mcsm-test-{}", std::process::id());
        let exe = r"D:\게임 폴더\App.exe";
        let ours = make(&format!(r"{root}\ours"));
        let other = make(&format!(r"{root}\other"));
        for (key, icon) in [(&ours, exe), (&other, r"D:\other\app.exe")] {
            assert!(key.set_text(ICON, icon) && key.set_text(VERSION, "0.1.0"));
        }
        make(&format!(r"{root}\bare"));

        let running = Path::new(r"d:\게임 폴더\app.exe");
        note_in(HKEY_CURRENT_USER, &root, running, "0.2.0");
        note_in(HKEY_CURRENT_USER, r"Software\mcsm-none", running, "0.2.0");

        let said = [&ours, &other].map(|key| key.text(VERSION).unwrap());
        drop((ours, other));
        let name = wide(&root);
        // SAFETY: the name ends in a zero. The key was made above.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, name.as_ptr()) };
        assert_eq!(said, ["0.2.0", "0.1.0"]);
    }

    /// The exe is told where it is by its own entry alone, and only where both agree.
    #[test]
    fn the_one_folder_is_that_of_the_entry_of_this_exe() {
        let root = format!(r"Software\mcsm-test-{}-one", std::process::id());
        let entry = |name: &str, icon: &str, one: Option<&str>| {
            let key = make(&format!(r"{root}\{name}"));
            assert!(key.set_text(ICON, icon));
            if let Some(one) = one {
                assert!(key.set_text(ONE_FOLDER, one));
            }
        };
        entry("ours", r"D:\게임 폴더\app\App.exe", Some(r"D:\게임 폴더"));
        entry("bare", r"D:\bare\app\app.exe", None);
        // Its folder is not the one the exe is in.
        entry("moved", r"D:\moved\app\app.exe", Some(r"D:\other"));
        entry("flat", r"D:\flat\app.exe", Some(r"D:\flat"));

        let one = |exe: &str| one_folder_in(HKEY_CURRENT_USER, &root, Path::new(exe));
        let found = [
            one(r"d:\게임 폴더\APP\app.exe"),
            one(r"D:\bare\app\app.exe"),
            one(r"D:\moved\app\app.exe"),
            one(r"D:\flat\app.exe"),
            one(r"D:\none\app\app.exe"),
        ];
        let none = one_folder_in(HKEY_CURRENT_USER, r"Software\mcsm-none", Path::new("a"));
        let name = wide(&root);
        // SAFETY: the name ends in a zero. The key was made above.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, name.as_ptr()) };
        let ours = Some(PathBuf::from(r"D:\게임 폴더"));
        assert_eq!(found, [ours, None, None, None, None]);
        assert_eq!(none, None);
    }
}
