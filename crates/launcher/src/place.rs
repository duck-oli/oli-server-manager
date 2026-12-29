//! The one folder of the launcher: which one is offered, which ones do, and why one
//! does not, in the words the friend is told. The setup asks this before it copies
//! anything, see `setup.rs`.
//!
//! The program is in `app` in that folder, and the game files, Java, the games and
//! the cache beside it. What the launcher knows of the friend is never there.

use std::{
    io::ErrorKind,
    os::windows::ffi::OsStrExt as _,
    path::{Component, Path, PathBuf, Prefix},
};

use sha2::{Digest as _, Sha256};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};

use crate::paths::{APP_ID, APP_NAME};

/// The name of the exe, as `tools/launcher.iss` has it.
pub const EXE: &str = "oli-launcher.exe";
/// The folder of the program in the one folder.
pub const PROGRAM: &str = "app";
/// The file the setup leaves in the one folder it took: what is beside it the launcher
/// made, and the removal takes nothing from a folder without it.
pub const MARK: &str = ".oli-launcher";
/// Those of its folders that a player can have of their own under the same names, and
/// that the removal takes.
const LARGE: [&str; 5] = ["minecraft", "java", "games", "cache", "tmp"];
/// The folders the launcher has in the one folder, and where it was not installed.
const OURS: [&str; 8] = [
    PROGRAM,
    "minecraft",
    "java",
    "games",
    "cache",
    "tmp",
    "state",
    "log",
];
/// The room a first game takes with its Java, and the launcher itself.
pub const ROOM: u64 = 2 << 30;
/// `DRIVE_FIXED` of `GetDriveTypeW`.
const FIXED: u32 = 3;
/// `FILE_PERSISTENT_ACLS` of `GetVolumeInformationW`.
const KEEPS_RIGHTS: u32 = 0x8;

/// Why a folder does not do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It does not say from the drive on where it is.
    NotFull,
    /// The code page of the PC cannot write it: Java finds neither its own libraries
    /// nor those of the game there.
    Letters,
    /// It has a sign in its name at which Java parts what it is told: `;` between the
    /// libraries, `!` in the address of a file in a jar.
    Signs,
    /// On a network drive or one that can be taken out.
    Away,
    /// Its drive keeps no rights, so every account of the PC could change the programs
    /// in it. The launcher does not start from such a folder.
    NoRights,
    /// The folder of Windows, or one Windows uses.
    Windows,
    /// OneDrive would send the game files away and take them from the disk.
    OneDrive,
    /// Something else is in it, and in the folder of the launcher's name in it.
    Others,
    /// Another account of the PC can change it.
    Open,
    /// There is less room than [`ROOM`].
    Room,
    /// The friend said no to Windows.
    Declined,
    /// An administrator gave it, and it still cannot be written to.
    NotTaken,
    /// Nothing can be written there.
    Closed,
}

impl Why {
    /// What the friend is told: what it is, and what to choose.
    pub fn words(self) -> &'static str {
        match self {
            Why::NotFull => r"폴더 위치가 올바르지 않습니다. C:\처럼 드라이브부터 적어 주세요.",
            Why::Letters => {
                "이 PC에서는 게임이 읽지 못하는 글자가 폴더 이름에 있습니다. \
                 영어와 숫자로 된 폴더를 고르세요."
            }
            Why::Signs => {
                "폴더 이름에 ; 이나 ! 가 있으면 게임을 켤 수 없습니다. \
                 이 글자가 없는 폴더를 고르세요."
            }
            Why::Away => {
                "네트워크 드라이브나 USB 드라이브는 쓸 수 없습니다. 이 PC의 드라이브를 고르세요."
            }
            Why::NoRights => {
                "이 드라이브는 형식(FAT, exFAT) 때문에 쓸 수 없습니다. 다른 드라이브를 고르세요."
            }
            Why::Windows => "Windows가 쓰는 폴더입니다. 다른 폴더를 고르세요.",
            Why::OneDrive => "OneDrive 폴더는 쓸 수 없습니다. 다른 폴더를 고르세요.",
            Why::Others => "다른 파일이 들어 있는 폴더입니다. 빈 폴더를 고르세요.",
            Why::Open => "이 PC의 다른 계정이 바꿀 수 있는 폴더입니다. 다른 폴더를 고르세요.",
            Why::Room => {
                "디스크 공간이 모자랍니다. 2 GB가 필요합니다. \
                 공간을 비우거나 다른 드라이브를 고르세요."
            }
            Why::Declined => {
                "관리자 권한을 허용하지 않아 이 폴더를 쓸 수 없습니다. \
                 다시 시도하거나 다른 폴더를 고르세요."
            }
            Why::NotTaken => "이 폴더의 권한을 바꾸지 못했습니다. 다른 폴더를 고르세요.",
            Why::Closed => "이 폴더에는 쓸 수 없습니다. 다른 폴더를 고르세요.",
        }
    }

    /// Why the core would not have a folder.
    pub fn of(error: &mcsm_core::Error) -> Why {
        use mcsm_core::Error;
        match error {
            Error::NeedsRights { .. } | Error::RightsDeclined => Why::Declined,
            Error::NoRights(_) => Why::Windows,
            Error::RightsNotTaken | Error::RightsNotPutBack => Why::NotTaken,
            Error::UnsafeFolder(_) => Why::Open,
            Error::DiskFull { .. } => Why::Room,
            _ => Why::Closed,
        }
    }
}

/// What kind of drive a folder is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drive {
    /// One of this PC that keeps rights.
    Here,
    /// A share, or one that can be taken out.
    Away,
    /// One of this PC that keeps no rights, such as FAT.
    NoRights,
}

/// What the PC says that the answer depends on. A test has its own.
#[derive(Debug, Clone)]
pub struct Pc {
    /// `%LOCALAPPDATA%`.
    pub local: PathBuf,
    /// `%ProgramData%`.
    pub data: PathBuf,
    pub windows: PathBuf,
    /// The folders OneDrive keeps in step.
    pub one_drive: Vec<PathBuf>,
    /// Who the user is, as Windows writes it.
    pub sid: String,
    /// Whether the code page of the PC can write this.
    pub writes: fn(&str) -> bool,
    pub drive: fn(&Path) -> Drive,
    /// What can still be written to the drive of a folder that is there.
    pub free: fn(&Path) -> Option<u64>,
}

impl Pc {
    /// This PC, for the user of this process. `None` if Windows does not say where
    /// its folders are.
    pub fn real() -> Option<Pc> {
        let folder = |name: &str| {
            let value = std::env::var_os(name).filter(|value| !value.is_empty())?;
            Some(PathBuf::from(value)).filter(|path| path.is_absolute())
        };
        let synced = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"];
        Some(Pc {
            local: folder("LOCALAPPDATA")?,
            data: folder("ProgramData")?,
            windows: folder("SystemRoot")?,
            one_drive: synced.into_iter().filter_map(folder).collect(),
            sid: mcsm_core::rights::user_sid().ok()?,
            writes: in_code_page,
            drive: drive_of,
            free: mcsm_core::metrics::drive_free,
        })
    }
}

/// Whether the code page of Windows has every letter of `text`.
pub fn in_code_page(text: &str) -> bool {
    crate::game::in_code_page(text).is_some()
}

/// The top of the drive `path` is on, as `X:\`. `None` for a share and for what is not
/// whole.
fn top_of(path: &Path) -> Option<PathBuf> {
    match path.components().next()? {
        Component::Prefix(prefix) if matches!(prefix.kind(), Prefix::Disk(_)) => {
            let mut top = PathBuf::from(prefix.as_os_str());
            top.push(r"\");
            path.has_root().then_some(top)
        }
        _ => None,
    }
}

fn drive_of(path: &Path) -> Drive {
    let Some(top) = top_of(path) else {
        return Drive::Away;
    };
    let top: Vec<u16> = top.as_os_str().encode_wide().chain([0]).collect();
    let mut flags = 0;
    // SAFETY: the path ends in a zero, `flags` outlives the call, and nothing else is
    // asked for.
    let (kind, told) = unsafe {
        let told = GetVolumeInformationW(
            top.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        );
        (GetDriveTypeW(top.as_ptr()), told != 0)
    };
    match kind {
        FIXED if told && flags & KEEPS_RIGHTS == 0 => Drive::NoRights,
        FIXED => Drive::Here,
        _ => Drive::Away,
    }
}

/// How Windows compares the names of a path.
fn names(path: &Path) -> Vec<String> {
    let name = |part: Component| part.as_os_str().to_string_lossy().to_lowercase();
    path.components().map(name).collect()
}

/// Whether `path` is `folder` or in it.
fn is_in(path: &Path, folder: &Path) -> bool {
    names(path).starts_with(&names(folder))
}

/// The folder that is offered: where the launcher keeps the rest. If the code page of
/// the PC cannot write that, as with a user's name it lacks the letters of, a folder of
/// this user's own among the data of the programs, which every code page writes.
pub fn default_folder(pc: &Pc) -> PathBuf {
    let usual = pc.local.join(APP_ID);
    if usual.to_str().is_some_and(pc.writes) {
        return usual;
    }
    // Not the SID itself: the name tells nothing of the user, and is the same each time.
    let hash = Sha256::digest(pc.sid.as_bytes());
    let name: String = hash[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    pc.data.join(format!("{APP_ID}-{name}"))
}

/// Whether something is at `path` that is no empty folder.
fn has_content(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_some(),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

fn is_link(found: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    // FILE_ATTRIBUTE_REPARSE_POINT
    found.file_attributes() & 0x400 != 0
}

/// Whether `one` is a folder that only the launcher makes: the one with its records, or
/// the one that is offered, see [`default_folder`].
fn is_usual(pc: &Pc, one: &Path) -> bool {
    [pc.local.join(APP_ID), default_folder(pc)]
        .iter()
        .any(|usual| names(usual) == names(one))
}

/// Whether the folder at `one` is the launcher's, or can become it: it holds the
/// program or the mark of the setup, or it is the usual one and holds nothing but
/// folders under the names the launcher gives its own, with nothing in the [`LARGE`]
/// ones, as after a removal that left its records: while something is in those, the mark
/// stays. The records say nothing of the folder: they are in the usual one wherever the
/// launcher is. Nor do names alone: a player calls folders of their own `minecraft` and
/// `games`, and a copy as they like, and the removal would take those. A link is none of
/// them, and an `app` without the program in it is another program's.
fn is_ours(pc: &Pc, one: &Path) -> bool {
    if one.join(PROGRAM).join(EXE).is_file() || one.join(MARK).is_file() {
        return true;
    }
    if !is_usual(pc, one) {
        return false;
    }
    let ours = |entry: std::fs::DirEntry| {
        let name = entry.file_name();
        OURS.iter().any(|ours| name.eq_ignore_ascii_case(ours))
            && std::fs::symlink_metadata(entry.path())
                .is_ok_and(|found| found.is_dir() && !is_link(&found))
            && !(name.eq_ignore_ascii_case(PROGRAM) && has_content(&entry.path()))
    };
    let only_ours = match std::fs::read_dir(one) {
        Ok(mut entries) => entries.all(|entry| entry.is_ok_and(ours)),
        Err(error) => error.kind() == ErrorKind::NotFound,
    };
    only_ours && !LARGE.iter().any(|large| has_content(&one.join(large)))
}

/// The one folder that comes of what the friend chose, if it does: a drive, and a
/// folder with something else in it, get a folder of the launcher's name, so that
/// nothing lies about there. Nothing is made or changed.
///
/// What it takes to write there is not looked at: see `setup.rs`.
pub fn settle(pc: &Pc, wanted: &Path) -> Result<PathBuf, Why> {
    if !wanted.is_absolute() {
        return Err(Why::NotFull);
    }
    let one = std::path::absolute(wanted).map_err(|_| Why::NotFull)?;
    // Without a slash at the end.
    let mut one: PathBuf = one.components().collect();
    // A file is no folder, and nothing is made in one.
    if std::fs::metadata(&one).is_ok_and(|found| !found.is_dir()) {
        return Err(Why::Others);
    }
    if one.parent().is_none() || (has_content(&one) && !is_ours(pc, &one)) {
        one.push(APP_NAME);
        if has_content(&one) && !is_ours(pc, &one) {
            return Err(Why::Others);
        }
    }
    if !one.to_str().is_some_and(pc.writes) {
        return Err(Why::Letters);
    }
    // The libraries of the game lie in this folder, and Java is told them in one list.
    if one.to_string_lossy().contains([';', '!']) {
        return Err(Why::Signs);
    }
    match (pc.drive)(&one) {
        Drive::Here => {}
        Drive::Away => return Err(Why::Away),
        Drive::NoRights => return Err(Why::NoRights),
    }
    if is_in(&one, &pc.windows) {
        return Err(Why::Windows);
    }
    if pc.one_drive.iter().any(|synced| is_in(&one, synced)) {
        return Err(Why::OneDrive);
    }
    let there = one.ancestors().find(|folder| folder.exists());
    match there.and_then(|there| (pc.free)(there)) {
        Some(free) if free < ROOM => Err(Why::Room),
        _ => Ok(one),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ascii(text: &str) -> bool {
        text.is_ascii()
    }

    /// By a name on the way, as no test has such drives.
    fn by_name(path: &Path) -> Drive {
        let text = path.to_string_lossy().to_lowercase();
        if text.contains("share") || text.contains("stick") {
            Drive::Away
        } else if text.contains("fat") {
            Drive::NoRights
        } else {
            Drive::Here
        }
    }

    fn plenty(_: &Path) -> Option<u64> {
        Some(ROOM)
    }

    fn pc(root: &Path) -> Pc {
        Pc {
            local: root.join("local"),
            data: root.join("data"),
            windows: root.join("Windows"),
            one_drive: vec![root.join("OneDrive")],
            sid: "S-1-5-21-1-2-3-1001".to_owned(),
            writes: ascii,
            drive: by_name,
            free: plenty,
        }
    }

    #[test]
    fn the_folder_that_is_offered_is_where_the_rest_is_kept() {
        let pc = pc(Path::new(r"X:\pc"));
        assert_eq!(default_folder(&pc), Path::new(r"X:\pc\local\oli-launcher"));
    }

    /// With a user's name the code page lacks, Java finds nothing below the profile.
    #[test]
    fn a_profile_the_code_page_cannot_write_gets_a_folder_among_the_data() {
        let mut pc = pc(Path::new(r"X:\pc"));
        pc.local = PathBuf::from(r"X:\Users\ผู้ใช้\AppData\Local");
        let offered = default_folder(&pc);
        let name = offered.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(offered.parent(), Some(Path::new(r"X:\pc\data")));
        assert!(
            name.starts_with("oli-launcher-") && name.len() == 29,
            "{name}"
        );
        assert!(name.is_ascii() && !name.contains("1001"), "{name}");
        // The same one each time, and another for another user.
        assert_eq!(default_folder(&pc), offered);
        pc.sid = "S-1-5-21-1-2-3-1002".to_owned();
        assert_ne!(default_folder(&pc), offered);
        // And it is one that does.
        let temp = tempfile::tempdir().unwrap();
        pc.data = temp.path().join("data");
        assert_eq!(settle(&pc, &default_folder(&pc)), Ok(default_folder(&pc)));
    }

    #[test]
    fn a_folder_that_does_is_taken_as_it_is_written() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc(temp.path());
        let new = temp.path().join("games").join("oli");
        assert_eq!(settle(&pc, &new), Ok(new.clone()));
        std::fs::create_dir_all(&new).unwrap();
        let slashed = PathBuf::from(format!(r"{}\", new.display()));
        assert_eq!(settle(&pc, &slashed), Ok(new.clone()));
        // Nothing is made by asking.
        assert_eq!(std::fs::read_dir(&new).unwrap().count(), 0);
        assert_eq!(
            settle(&pc, Path::new(r"C:\")),
            Ok(r"C:\oli launcher".into())
        );
    }

    #[test]
    fn a_folder_with_other_things_in_it_gets_one_of_the_launchers_name() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc(temp.path());
        let full = temp.path().join("full");
        std::fs::create_dir_all(full.join("photos")).unwrap();
        let inner = full.join("oli launcher");
        assert_eq!(settle(&pc, &full), Ok(inner.clone()));
        // And that one too must be nobody else's.
        std::fs::create_dir(&inner).unwrap();
        assert_eq!(settle(&pc, &full), Ok(inner.clone()));
        std::fs::write(inner.join("notes.txt"), "").unwrap();
        assert_eq!(settle(&pc, &full), Err(Why::Others));
        // Chosen itself, it is a folder with other things in it as any.
        assert_eq!(settle(&pc, &inner), Ok(inner.join("oli launcher")));
        // A file is no folder.
        let file = temp.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(settle(&pc, &file), Err(Why::Others));
    }

    /// The names are those a player gives folders of their own: the removal would take
    /// a copy of their game with its worlds.
    #[test]
    fn a_folder_of_the_friends_own_is_not_the_launchers_by_the_names_in_it() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc(temp.path());
        let theirs = temp.path().join("Games");
        for own in ["Minecraft", "games"] {
            std::fs::create_dir_all(theirs.join(own).join("saves")).unwrap();
        }
        assert_eq!(settle(&pc, &theirs), Ok(theirs.join("oli launcher")));
        // What the setup took before bears its mark, whatever it is called.
        std::fs::write(theirs.join(MARK), "").unwrap();
        assert_eq!(settle(&pc, &theirs), Ok(theirs.clone()));
    }

    /// Also at the very place the launcher takes: a copy of the game can lie there that
    /// no launcher has made.
    #[test]
    fn the_usual_folder_is_the_launchers_only_by_what_it_left_there() {
        for large in ["Minecraft", "java", "games", "cache", "tmp"] {
            let temp = tempfile::tempdir().unwrap();
            let pc = pc(temp.path());
            let usual = default_folder(&pc);
            std::fs::create_dir_all(usual.join(large)).unwrap();
            std::fs::create_dir_all(usual.join("state").join("core")).unwrap();
            // There is nothing yet that could be anyone's.
            assert_eq!(settle(&pc, &usual), Ok(usual.clone()), "{large}");
            std::fs::create_dir(usual.join(large).join("saves")).unwrap();
            let beside = usual.join("oli launcher");
            assert_eq!(settle(&pc, &usual), Ok(beside.clone()), "{large}");
            // The records are there also of a launcher that was somewhere else.
            for kept in ["key", "servers.json", "choices.json"] {
                std::fs::write(usual.join("state").join(kept), "").unwrap();
            }
            assert_eq!(settle(&pc, &usual), Ok(beside), "{large}");
            // An installation of 1.0.0 leaves its mark while one of these is there.
            std::fs::write(usual.join(MARK), "").unwrap();
            assert_eq!(settle(&pc, &usual), Ok(usual), "{large}");
        }
    }

    #[test]
    fn what_the_launcher_left_there_is_its_own() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc(temp.path());
        // After a removal that left what is kept, in the usual folder.
        let usual = pc.local.join("OLI-Launcher");
        for left in ["games", "state", "LOG"] {
            std::fs::create_dir_all(usual.join(left)).unwrap();
        }
        std::fs::write(usual.join("state").join("key"), [7; 32]).unwrap();
        assert_eq!(settle(&pc, &usual), Ok(usual.clone()));
        let left_in = |one: &Path| {
            for left in ["games", "state", "LOG"] {
                std::fs::create_dir_all(one.join(left).join("inner")).unwrap();
            }
            std::fs::write(one.join("state").join("key"), [7; 32]).unwrap();
        };
        // A name alone says nothing: a copy of the friend's own can be called so. Nor do
        // the records in the usual folder, which are there wherever the launcher was.
        for named in [
            "oli launcher",
            "oli-launcher",
            "oli-launcher-backup",
            "local/oli-launcher",
        ] {
            let one = temp.path().join(named);
            left_in(&one);
            assert_eq!(settle(&pc, &one), Ok(one.join("oli launcher")), "{named}");
            std::fs::write(one.join(MARK), "").unwrap();
            assert_eq!(settle(&pc, &one), Ok(one.clone()), "{named}");
        }
        let one = temp.path().join("one");
        std::fs::create_dir_all(one.join("games")).unwrap();
        assert_eq!(settle(&pc, &one), Ok(one.join("oli launcher")));
        // With the program in it, whatever else is there.
        let app = one.join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join("other.exe"), "").unwrap();
        assert_eq!(settle(&pc, &one), Ok(one.join("oli launcher")));
        std::fs::write(app.join(EXE), "").unwrap();
        std::fs::write(one.join("notes.txt"), "").unwrap();
        assert_eq!(settle(&pc, &one), Ok(one.clone()));
    }

    #[test]
    fn what_does_not_do_is_told_with_its_reason() {
        let temp = tempfile::tempdir().unwrap();
        let mut pc = pc(temp.path());
        let at = |name: &str| temp.path().join(name).join("oli");
        let said = |pc: &Pc, folder: &Path| settle(pc, folder).unwrap_err();
        assert_eq!(said(&pc, Path::new(r"games\oli")), Why::NotFull);
        assert_eq!(said(&pc, Path::new(r"C:games")), Why::NotFull);
        assert_eq!(said(&pc, &at("게임")), Why::Letters);
        // Java parts its list of libraries at the one, and a loader its addresses at
        // the other.
        assert_eq!(said(&pc, &at("a;b")), Why::Signs);
        assert_eq!(said(&pc, &at("wow!")), Why::Signs);
        assert_eq!(said(&pc, &at("share")), Why::Away);
        assert_eq!(said(&pc, &at("stick")), Why::Away);
        assert_eq!(said(&pc, &at("fat")), Why::NoRights);
        assert_eq!(said(&pc, &temp.path().join("WINDOWS")), Why::Windows);
        assert_eq!(
            said(&pc, &temp.path().join(r"windows\Temp\oli")),
            Why::Windows
        );
        assert_eq!(said(&pc, &temp.path().join(r"onedrive\문서")), Why::Letters);
        assert_eq!(
            said(&pc, &temp.path().join(r"onedrive\Docs")),
            Why::OneDrive
        );
        assert_eq!(
            settle(&pc, &temp.path().join("Windows10")),
            Ok(temp.path().join("Windows10"))
        );
        pc.free = |_| Some(ROOM - 1);
        assert_eq!(said(&pc, &at("small")), Why::Room);
        // Where Windows does not say, the work tells if it is full.
        pc.free = |_| None;
        assert_eq!(settle(&pc, &at("unknown")), Ok(at("unknown")));
        // Nothing was made by asking.
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn this_pc_tells_its_own_drives_apart() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(drive_of(temp.path()), Drive::Here);
        assert_eq!(drive_of(Path::new(r"\\server\share\oli")), Drive::Away);
        assert_eq!(drive_of(Path::new(r"oli")), Drive::Away);
        let pc = Pc::real().unwrap();
        assert!(pc.local.is_absolute() && pc.sid.starts_with("S-1-"));
        assert!((pc.free)(temp.path()).is_some());
    }

    /// The words name what to choose, and the room they speak of is the one asked for.
    #[test]
    fn every_reason_says_what_to_choose() {
        let all = [
            Why::NotFull,
            Why::Letters,
            Why::Signs,
            Why::Away,
            Why::NoRights,
            Why::Windows,
            Why::OneDrive,
            Why::Others,
            Why::Open,
            Why::Room,
            Why::Declined,
            Why::NotTaken,
            Why::Closed,
        ];
        for why in all {
            let words = why.words();
            assert!(words.ends_with("세요."), "{words}");
            assert!(!words.contains("  "), "{words}");
        }
        assert_eq!(ROOM, 2 << 30);
        assert!(Why::Room.words().contains("2 GB"));
    }
}
