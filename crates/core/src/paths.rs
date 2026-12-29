//! Where the app keeps things, and how folder names are made.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData,
    FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
    FOLDERID_Public, FOLDERID_RoamingAppData, FOLDERID_SkyDrive, FOLDERID_UserProgramFiles,
    FOLDERID_Windows, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use crate::elevated::place::on_local_drive;
use crate::places::Chosen;
#[cfg(test)]
use crate::rights::Elevation;
use crate::{APP_ID, Error, Result};

/// Longest folder name made from a server name, in characters. Server folders
/// hold deep library trees, so a long name can push files past Windows' limit.
const MAX_DIR_NAME: usize = 64;

/// The longest name a file can have, in units of UTF-16.
pub(crate) const MAX_FILE_NAME: usize = 255;

/// Where the default backup folders of the servers beside it are, so it is no
/// server's: backups cannot be in a server's folder.
pub(crate) const BACKUPS_DIR: &str = "_backups";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Default parent of new server folders.
    pub servers: PathBuf,
    pub java: PathBuf,
    pub cache: PathBuf,
    pub tmp: PathBuf,
    /// Where Spigot is built.
    pub buildtools: PathBuf,
    pub logs: PathBuf,
    /// What is given to the Java of a server beside the server.
    pub agent: PathBuf,
    /// The app's own records, such as the server list and settings.
    pub state: PathBuf,
    /// The folders of the app with all that is in them: the ones above, and the one
    /// all accounts of the PC share. They are emptied without asking, so no server
    /// is ever in one.
    pub own: Vec<PathBuf>,
    /// The app's folder below the local app data, where its records always are.
    pub(crate) app: PathBuf,
    /// The one all accounts of the PC share, as those find it who make it.
    pub(crate) shared: Option<PathBuf>,
    /// Where the user has the app keep the rest, if not in `app`.
    pub(crate) chosen: Chosen,
    /// Folders of the user and of Windows that are never a server's.
    pub protected: Protected,
    /// A folder that stands for a drive of a PC of its own where rights are
    /// asked about: a temporary folder is never right on one. In the tests only,
    /// so that no setting and no command line reaches it.
    #[cfg(test)]
    pub(crate) stand_in: Option<PathBuf>,
    /// How setup runs on that PC: with administrator rights or without.
    #[cfg(test)]
    pub(crate) elevation: Elevation,
    /// Whether nobody but the user can sign in on that PC.
    #[cfg(test)]
    pub(crate) alone: bool,
    /// A folder that another account of that PC made: a test cannot make one.
    #[cfg(test)]
    pub(crate) of_another: Option<PathBuf>,
}

/// Trashing a server takes its whole folder along, so these cannot be one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Protected {
    /// Refused, and so is a folder that holds one. What is in them is not.
    pub folders: Vec<PathBuf>,
    /// Refused with all that is in them too.
    pub trees: Vec<PathBuf>,
    /// Those of them that only an administrator puts things in.
    pub locked: Vec<PathBuf>,
}

impl Paths {
    /// The folders of the signed-in user, as they are until the user chooses others:
    /// see [`crate::places::open`].
    pub fn detect() -> Result<Paths> {
        let var = |name: &'static str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .ok_or(Error::MissingEnv(name))
        };
        let mut paths = Paths::with_roots(&var("USERPROFILE")?, &var("LOCALAPPDATA")?);
        // Asked of Windows: the desktop and documents are often moved, such as
        // to OneDrive.
        let folders = [
            &FOLDERID_Profile,
            &FOLDERID_Desktop,
            &FOLDERID_Documents,
            &FOLDERID_Downloads,
            &FOLDERID_SkyDrive,
            &FOLDERID_Public,
            &FOLDERID_RoamingAppData,
            &FOLDERID_LocalAppData,
        ];
        let locked = [
            &FOLDERID_Windows,
            &FOLDERID_ProgramFiles,
            &FOLDERID_ProgramFilesX86,
            &FOLDERID_ProgramData,
        ];
        // Asked both ways, as those do who make it.
        paths.shared = var("ProgramData").ok().map(|root| root.join(APP_ID));
        let shared = [known_folder(&FOLDERID_ProgramData), var("ProgramData").ok()];
        for shared in shared.into_iter().flatten() {
            let shared = shared.join(APP_ID);
            if !paths.own.contains(&shared) {
                paths.own.push(shared);
            }
        }
        let protected = &mut paths.protected;
        protected
            .folders
            .extend(folders.into_iter().filter_map(known_folder));
        protected
            .locked
            .extend(locked.into_iter().filter_map(known_folder));
        protected.trees.clone_from(&protected.locked);
        protected
            .trees
            .extend(known_folder(&FOLDERID_UserProgramFiles));
        Ok(paths)
    }

    /// Paths under a given profile folder and local app data folder.
    pub fn with_roots(home: &Path, local: &Path) -> Paths {
        let app = local.join(APP_ID);
        Paths {
            servers: home.join("MinecraftServers"),
            java: app.join("java"),
            cache: app.join("cache"),
            tmp: app.join("tmp"),
            buildtools: app.join("buildtools"),
            logs: app.join("logs"),
            agent: app.join("agent"),
            state: app.join("state"),
            own: vec![app.clone()],
            app,
            shared: None,
            chosen: Chosen::default(),
            protected: Protected {
                folders: ["", "Desktop", "Documents", "Downloads"]
                    .map(|name| home.join(name))
                    .to_vec(),
                trees: Vec::new(),
                locked: Vec::new(),
            },
            #[cfg(test)]
            stand_in: None,
            #[cfg(test)]
            elevation: Elevation::AsUsual,
            #[cfg(test)]
            alone: false,
            #[cfg(test)]
            of_another: None,
        }
    }
}

/// Whether `path`, which a folder of somebody else's may name, may be looked at
/// for the server in `server_dir`: it is on a drive of this PC, or in that folder
/// wherever that is. To look at a path of the network tells the computer it names
/// who asks. Opens nothing.
pub fn may_look_at(path: &Path, server_dir: &Path) -> bool {
    let names = |path: &Path| -> Vec<String> {
        path.components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    on_local_drive(path) || names(path).starts_with(&names(server_dir))
}

/// Where Windows has one of its known folders. `None` if this PC has none.
pub(crate) fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut found = std::ptr::null_mut();
    // SAFETY: the id and `found` outlive the call. The folder is not made.
    let result = unsafe {
        SHGetKnownFolderPath(
            id,
            KF_FLAG_DONT_VERIFY as u32,
            std::ptr::null_mut(),
            &mut found,
        )
    };
    let folder = (result >= 0 && !found.is_null()).then(|| {
        // SAFETY: on success `found` is a string that ends in a zero.
        let length = (0..)
            .take_while(|&at| unsafe { *found.add(at) } != 0)
            .count();
        // SAFETY: and `length` units of it are before that zero.
        let units = unsafe { std::slice::from_raw_parts(found, length) };
        PathBuf::from(OsString::from_wide(units))
    });
    // SAFETY: what the call gave is freed here, also null.
    unsafe { CoTaskMemFree(found.cast()) };
    folder
}

/// Whether a name from outside can be a file in a folder of ours: no
/// separator or drive, not `..`, and a name Windows keeps as it is.
pub(crate) fn is_file_name(name: &str) -> bool {
    is_stored_name(name) && !is_device(name.split('.').next().unwrap_or(name))
}

/// `is_file_name` for a name that is on the disk, in a backup or in a record
/// of what is put back. There the name of a device is an ordinary one, as a
/// server can be made to write such a file: all of these are reached by `\\?\`
/// paths, which Windows takes as they are written.
pub(crate) fn is_stored_name(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= MAX_FILE_NAME
        // Also refuses `..` itself.
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
}

/// Turns a server's display name into a folder name Windows accepts.
///
/// `taken` says whether a name is in use; a number is added until it is not.
pub fn dir_name(display: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let safe: String = display
        .trim_start()
        .chars()
        .take(MAX_DIR_NAME)
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Windows silently drops trailing dots and spaces.
    let mut name = safe
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();
    if name.is_empty() {
        name = "server".to_string();
    }
    if name.eq_ignore_ascii_case(BACKUPS_DIR) {
        name.push('_');
    }
    let stem_len = name.find('.').unwrap_or(name.len());
    if is_device(&name[..stem_len]) {
        name.insert(stem_len, '_');
    }

    if !taken(&name) {
        return name;
    }
    let mut number = 2u32;
    loop {
        let candidate = format!("{name} ({number})");
        if !taken(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

/// Drops the `\\?\` prefix that `canonicalize` adds, where the plain spelling
/// names the same thing. Java and the shell do not accept the long form.
pub(crate) fn simplified(path: PathBuf) -> PathBuf {
    let Some(rest) = path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) else {
        return path;
    };
    let plain = if let Some(share) = rest.strip_prefix(r"UNC\") {
        format!(r"\\{share}")
    } else if rest.get(1..3) == Some(r":\") {
        rest.to_string()
    } else {
        return path;
    };
    // Without the prefix Windows limits the length and rewrites some names.
    let same = plain.encode_utf16().count() < 260
        && plain.split('\\').all(|part| {
            let stem = part.split('.').next().unwrap_or(part);
            !is_device(stem) && !part.ends_with(['.', ' '])
        });
    if same { PathBuf::from(plain) } else { path }
}

/// Whether Windows reads this name, before any extension, as a device.
pub(crate) fn is_device(stem: &str) -> bool {
    let stem = stem.trim_end().to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    port.is_some_and(|number| {
        let mut chars = number.chars();
        matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn dir_name_is_safe_on_windows() {
        let free = |_: &str| false;
        assert_eq!(dir_name("참나무 마을", &free), "참나무 마을");
        assert_eq!(dir_name("우리 서버?", &free), "우리 서버_");
        assert_eq!(dir_name("a/b:c", &free), "a_b_c");
        assert_eq!(dir_name("CON", &free), "CON_");
        assert_eq!(dir_name("끝. ", &free), "끝");
        assert_eq!(dir_name("???", &free), "___");
        assert_eq!(dir_name("  ", &free), "server");
    }

    #[test]
    fn dir_name_avoids_taken_names_ignoring_case() {
        let taken = |n: &str| ["survival", "survival (2)"].contains(&n.to_lowercase().as_str());
        assert_eq!(dir_name("Survival", &taken), "Survival (3)");
    }

    #[test]
    fn dir_name_cannot_be_a_device_or_leave_the_folder() {
        let free = |_: &str| false;
        assert_eq!(dir_name("..", &free), "server");
        assert_eq!(dir_name("..\\..", &free), ".._");
        assert_eq!(dir_name("con.world", &free), "con_.world");
        assert_eq!(dir_name("lpt1", &free), "lpt1_");
        assert_eq!(dir_name("COM10", &free), "COM10");
    }

    #[test]
    fn no_folder_gets_the_name_of_the_folder_of_the_backups() {
        let free = |_: &str| false;
        assert_eq!(dir_name("_backups", &free), "_backups_");
        assert_eq!(dir_name("_Backups. ", &free), "_Backups_");
        assert_eq!(dir_name("_backups 2", &free), "_backups 2");
    }

    #[test]
    fn dir_name_is_short_enough_for_a_folder() {
        let free = |_: &str| false;
        assert_eq!(dir_name(&"가".repeat(300), &free), "가".repeat(64));
        // A cut must not leave the trailing dot Windows would drop.
        let cut_at_dot = format!("{}.b", "a".repeat(63));
        assert_eq!(dir_name(&cut_at_dot, &free), "a".repeat(63));
    }

    #[test]
    fn resolved_paths_lose_the_long_prefix_only_when_safe() {
        let simple = |path: &str| simplified(PathBuf::from(path)).display().to_string();
        assert_eq!(simple(r"\\?\C:\servers\a"), r"C:\servers\a");
        assert_eq!(simple(r"\\?\C:\"), r"C:\");
        assert_eq!(simple(r"\\?\UNC\nas\mc\a"), r"\\nas\mc\a");
        // These would name something else, or nothing, without the prefix.
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        for kept in [
            r"\\?\C:\servers\con",
            r"\\?\C:\servers\nul.old\a",
            r"\\?\C:\servers\a.",
            r"\\?\C:\servers\a \b",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\a",
            long.as_str(),
        ] {
            assert_eq!(simple(kept), kept);
        }
    }

    #[test]
    fn two_dots_inside_a_name_are_ordinary() {
        for name in ["a..b.jar", "..a", "a..b"] {
            assert!(is_file_name(name), "{name}");
        }
        for name in [".", "..", "...", "a..", "a/..", r"..\a", "a/../b"] {
            assert!(!is_file_name(name), "{name}");
        }
    }

    #[test]
    fn the_name_of_a_device_is_ordinary_only_where_it_is_stored() {
        for name in [
            "con", "Aux.dat", "NUL", "com1.yml", "lpt9", "prn.a.b", "CONOUT$", "COM¹",
        ] {
            assert!(!is_file_name(name), "{name}");
            assert!(is_stored_name(name), "{name}");
        }
        for name in [
            "", "..", "a.", "a ", "a:b", "a/b", r"a\b", "a\nb", "con.", "nul ",
        ] {
            assert!(!is_stored_name(name), "{name:?}");
        }
    }

    #[test]
    fn a_name_is_no_longer_than_windows_makes_one() {
        for name in ["a".repeat(255), "가".repeat(255), "🌲".repeat(127)] {
            assert!(is_file_name(&name));
            assert!(!is_file_name(&format!("{name}🌲")));
        }
    }

    #[test]
    fn windows_tells_where_its_folders_are() {
        let windows = known_folder(&FOLDERID_Windows).unwrap();
        let root = std::env::var("SystemRoot").unwrap();
        assert!(
            windows.as_os_str().eq_ignore_ascii_case(&root),
            "{windows:?}"
        );
    }

    #[test]
    fn the_folder_all_accounts_share_is_the_apps_own_too() {
        let paths = Paths::detect().unwrap();
        let shared = PathBuf::from(std::env::var_os("ProgramData").unwrap()).join(APP_ID);
        assert!(paths.own.contains(&shared), "{:?}", paths.own);
        assert!(paths.own.iter().any(|own| paths.state.starts_with(own)));
    }

    #[test]
    fn default_paths() {
        let p = Paths::with_roots(
            Path::new("C:/Users/u"),
            Path::new("C:/Users/u/AppData/Local"),
        );
        assert_eq!(p.servers, Path::new("C:/Users/u/MinecraftServers"));
        assert_eq!(
            p.java,
            Path::new("C:/Users/u/AppData/Local/mc-server-manager/java")
        );
    }
}
