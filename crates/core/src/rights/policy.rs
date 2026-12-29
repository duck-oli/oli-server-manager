//! Which folder may be given to a user, told from its path and from whether
//! anything is in it. Nothing here looks at a disk: what Windows says about this
//! PC is handed in.
//!
//! The app asks this before it bothers the user, and the run with administrator
//! rights asks it again of what it finds itself.

use super::{Never, Use};

/// What Windows says about this PC. Every path is a full one in the plain
/// spelling, with the names the folders really have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Pc {
    /// Windows' own folder: never given, with all that is in it.
    pub(super) windows: String,
    /// Folders that are never given themselves: those of the programs, of their
    /// data and of the users.
    pub(super) own: Vec<String>,
    /// The folders a folder has to be right in to be given: a drive of this PC
    /// and the two folders of the programs. Nothing deeper is: there it could be
    /// a place that a program of another account loads from. What a service may
    /// look for in an empty folder right there cannot be known: the user has
    /// chosen the folder and agreed.
    pub(super) parents: Vec<String>,
    /// The folder of every user of this PC, as Windows keeps them for all to read
    /// and for administrators to write. `None` if they are not to be had.
    pub(super) profiles: Option<Vec<String>>,
    /// The owner and the list a new folder is made with, before the user is let
    /// in. Of Windows it is [`MAKING`]; only a test, which has no rights to make a
    /// folder of the administrators, hands in another.
    pub(super) making: String,
}

/// What a new folder is made with: it is the administrators', and for SYSTEM and
/// them alone. Nothing is taken over from the folder above, which others may be
/// able to write to.
pub(super) const MAKING: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// What is in the folder that is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Inside {
    /// The folder is not there yet.
    Missing,
    Empty,
    Filled,
}

/// What the app saw of the folder when it asked the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Seen {
    /// It was not there: it is made, and nothing that is there by then is taken
    /// for it.
    New,
    /// It was there, on the volume with this number and with this number on it:
    /// only that very folder is given.
    There(u32, u64),
}

impl Seen {
    /// How it is written for the run with rights.
    pub(super) fn word(self) -> String {
        match self {
            Seen::New => "new".to_string(),
            Seen::There(volume, file) => format!("{volume:08x}-{file:016x}"),
        }
    }

    /// What [`Seen::word`] wrote, and in no other spelling.
    pub(super) fn of_word(word: &str) -> Option<Seen> {
        let seen = match word.split_once('-') {
            None if word == "new" => Seen::New,
            Some((volume, file)) => Seen::There(
                u32::from_str_radix(volume, 16).ok()?,
                u64::from_str_radix(file, 16).ok()?,
            ),
            None => return None,
        };
        (seen.word() == word).then_some(seen)
    }
}

/// Names differ in case only.
fn key(path: &str) -> String {
    path.to_lowercase()
}

/// The names of `path` below `root`, if it is in there or is `root` itself.
fn below<'a>(path: &'a str, root: &str) -> Option<Vec<&'a str>> {
    let root = root.trim_end_matches('\\');
    if root.is_empty() || path.len() < root.len() || !path.is_char_boundary(root.len()) {
        return None;
    }
    let (start, rest) = path.split_at(root.len());
    if key(start) != key(root) {
        return None;
    }
    match rest.strip_prefix('\\') {
        Some(rest) => Some(rest.split('\\').filter(|name| !name.is_empty()).collect()),
        None => rest.is_empty().then(Vec::new),
    }
}

/// What Windows has right on a drive beside its known folders, or had there, and looks
/// for: given away, or made for a user, it would do for the user what only an
/// administrator may.
const OF_WINDOWS: [&str; 8] = [
    "system volume information",
    "recovery",
    "config.msi",
    "inetpub",
    "perflogs",
    "msocache",
    "documents and settings",
    "windows.old",
];

/// Whether a folder at `path` can be given at all, or why never. `path` is a full
/// one in the plain spelling, with the names the folders have.
pub(super) fn place(path: &str, pc: &Pc) -> Result<(), Never> {
    let names: Vec<&str> = match path.get(2..) {
        Some(rest) if rest.starts_with('\\') => rest.split('\\').skip(1).collect(),
        _ => return Err(Never::NotThisPc),
    };
    if names.iter().all(|name| name.is_empty()) {
        return Err(Never::Drive);
    }
    // What Windows keeps beside the folders of people on every drive.
    let first = key(names[0]);
    if first.starts_with('$') || OF_WINDOWS.contains(&&*first) {
        return Err(Never::System);
    }
    if below(path, &pc.windows).is_some() {
        return Err(Never::System);
    }
    let is = |folder: &String| below(path, folder).is_some_and(|names| names.is_empty());
    if pc.own.iter().any(is) {
        return Err(Never::System);
    }
    let right_in = |parent: &String| below(path, parent).is_some_and(|names| names.len() == 1);
    if pc.parents.iter().any(right_in) {
        Ok(())
    } else {
        Err(Never::Deeper)
    }
}

/// Whether `path`, written as for [`place`], is in one of the two folders of the
/// programs.
pub(super) fn is_among_programs(path: &str, pc: &Pc) -> bool {
    let mut programs = pc.parents.iter().filter(|parent| pc.own.contains(parent));
    programs.any(|parent| below(path, parent).is_some_and(|names| !names.is_empty()))
}

/// Whether a folder with this in it is given: only one with nothing in it, for
/// whatever it is.
pub(super) fn may_give(inside: Inside, what: Use) -> Result<(), Never> {
    match (inside, what) {
        (Inside::Missing | Inside::Empty, _) => Ok(()),
        // The words for it say what helps: to move the server.
        (Inside::Filled, Use::Import) => Err(Never::Server),
        (Inside::Filled, _) => Err(Never::OthersFiles),
    }
}

/// Whether this is how Windows writes the SID of a user of this PC, of a domain or
/// of an account with Microsoft or at work: `S-1-5-21-` and four numbers, or
/// `S-1-12-1-` and four. Whose it is, the run asks Windows.
pub(super) fn is_user_sid(text: &str) -> bool {
    let rest = text
        .strip_prefix("S-1-5-21-")
        .or_else(|| text.strip_prefix("S-1-12-1-"));
    let Some(rest) = rest else {
        return false;
    };
    let numbers: Vec<&str> = rest.split('-').collect();
    numbers.len() == 4
        && numbers.iter().all(|number| {
            // As Windows writes it, so that one user has one spelling.
            number
                .parse::<u32>()
                .is_ok_and(|value| value.to_string() == *number)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc() -> Pc {
        Pc {
            windows: r"C:\Windows".into(),
            own: [
                r"C:\Program Files",
                r"C:\Program Files (x86)",
                r"C:\ProgramData",
                r"C:\Users",
            ]
            .map(String::from)
            .to_vec(),
            parents: [
                r"C:\",
                r"D:\",
                r"C:\Program Files",
                r"C:\Program Files (x86)",
            ]
            .map(String::from)
            .to_vec(),
            ..Pc::default()
        }
    }

    #[test]
    fn only_a_folder_right_on_a_drive_or_among_the_programs_is_given() {
        for path in [
            r"C:\oli",
            r"D:\oli",
            r"D:\게임 서버",
            r"C:\Program Files\oli",
            r"C:\PROGRAM FILES\oli server manager",
            r"C:\program files (X86)\oli",
            // A name that only begins alike is another folder.
            r"C:\Windows.older",
            r"C:\Windows2",
            r"C:\Users2",
            r"C:\Recovery2",
            r"D:\Windows",
            r"D:\Users",
            r"D:\Program Files",
        ] {
            assert_eq!(place(path, &pc()), Ok(()), "{path}");
        }
        for path in [
            r"C:\oli\servers",
            r"D:\a\b\c",
            r"C:\Program Files\Vendor\oli",
            r"C:\Program Files\Vendor\App\app.exe.local",
            r"C:\Program Files (x86)\a\b",
            r"C:\ProgramData\oli",
            r"C:\ProgramData\Vendor\oli",
            r"C:\Users\me",
            r"C:\Users\me\Desktop\new",
            r"C:\Users\Public\new",
            r"D:\Program Files\oli",
            r"D:\Windows\new",
            // A drive Windows was not asked about.
            r"E:\oli",
        ] {
            assert_eq!(place(path, &pc()), Err(Never::Deeper), "{path}");
        }
    }

    #[test]
    fn what_windows_has_is_never_given() {
        for (path, why) in [
            (r"C:\", Never::Drive),
            (r"D:\", Never::Drive),
            (r"C:\Windows", Never::System),
            (r"C:\WINDOWS", Never::System),
            (r"c:\windows\System32", Never::System),
            (r"C:\Windows\new", Never::System),
            (r"C:\Windows\Temp\new\deep", Never::System),
            (r"C:\Program Files", Never::System),
            (r"C:\PROGRAM FILES", Never::System),
            (r"C:\Program Files (x86)", Never::System),
            (r"C:\ProgramData", Never::System),
            (r"C:\programdata", Never::System),
            (r"C:\Users", Never::System),
            (r"C:\USERS", Never::System),
            (r"C:\$Recycle.Bin", Never::System),
            (r"D:\$RECYCLE.BIN\new", Never::System),
            (r"D:\System Volume Information", Never::System),
            (r"C:\Recovery", Never::System),
            (r"C:\Config.Msi", Never::System),
            (r"D:\config.msi", Never::System),
            (r"C:\inetpub", Never::System),
            (r"C:\PerfLogs", Never::System),
            (r"C:\MSOCache", Never::System),
            (r"C:\Documents and Settings", Never::System),
            (r"C:\Windows.old", Never::System),
            // Not a full path on a drive.
            ("", Never::NotThisPc),
            ("C:", Never::NotThisPc),
            ("C:new", Never::NotThisPc),
            (r"\\pc\share\new", Never::NotThisPc),
            (r"\new", Never::NotThisPc),
        ] {
            assert_eq!(place(path, &pc()), Err(why), "{path}");
        }
    }

    #[test]
    fn a_folder_with_anything_in_it_is_not_given_for_any_use() {
        for what in Use::ALL {
            assert_eq!(may_give(Inside::Missing, what), Ok(()));
            assert_eq!(may_give(Inside::Empty, what), Ok(()));
            let why = match what {
                Use::Import => Never::Server,
                _ => Never::OthersFiles,
            };
            assert_eq!(may_give(Inside::Filled, what), Err(why));
        }
    }

    #[test]
    fn what_the_app_saw_is_written_in_one_way() {
        for seen in [
            Seen::New,
            Seen::There(0, 0),
            Seen::There(0xfeed_0001, 0x0001_0000_0000_2a3b),
            Seen::There(u32::MAX, u64::MAX),
        ] {
            assert_eq!(Seen::of_word(&seen.word()), Some(seen));
        }
        assert_eq!(Seen::There(1, 2).word(), "00000001-0000000000000002");
        for word in [
            "",
            "New",
            "new-",
            "-",
            "1-2",
            "00000001-2",
            "00000001-000000000000000g",
            "0000000G-0000000000000002",
            "0000000A-0000000000000002",
            "+0000001-0000000000000002",
            "00000001-0000000000000002-",
            "00000001-0000000000000002 ",
            "000000001-0000000000000002",
        ] {
            assert_eq!(Seen::of_word(word), None, "{word}");
        }
    }

    #[test]
    fn only_the_sid_of_a_user_is_taken() {
        for sid in [
            "S-1-5-21-1-2-3-1001",
            "S-1-5-21-3623811015-3361044348-30300820-1013",
            "S-1-5-21-0-0-0-500",
            "S-1-12-1-1234567890-1234567890-1234567890-4294967295",
        ] {
            assert!(is_user_sid(sid), "{sid}");
        }
        for sid in [
            "",
            "S-1-1-0",
            "S-1-5-18",
            "S-1-5-32-544",
            "S-1-5-21",
            "S-1-5-21-",
            "S-1-5-21-1-2-3",
            "S-1-5-21-1-2-3-4-5",
            "S-1-5-21-1-2-3-",
            "S-1-5-21-1--3-4",
            "S-1-5-21-1-2-3-01001",
            "S-1-5-21-1-2-3-+1001",
            "S-1-5-21-1-2-3-4294967296",
            "S-1-5-21-1-2-3-0x3e9",
            "S-1-5-21-1-2-3-1001 ",
            " S-1-5-21-1-2-3-1001",
            "s-1-5-21-1-2-3-1001",
            "S-1-12-1-1-2-3",
            "S-1-12-2-1-2-3-4",
            "S-1-5-80-1-2-3-4",
            "BA",
        ] {
            assert!(!is_user_sid(sid), "{sid}");
        }
    }
}
