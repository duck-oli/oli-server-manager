//! Which folder may be given to a user, told from its path and from what is in
//! it. Nothing here looks at a disk: what Windows says about this PC is handed in.
//!
//! The app asks this before it bothers the user, and the run with administrator
//! rights asks it again of what it finds itself.

use super::{Never, Use};

/// What Windows says about this PC. Every path is a full one in the plain
/// spelling, with the names the folders really have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Pc {
    pub(super) windows: String,
    /// `Program Files`, `Program Files (x86)` and `ProgramData`: where programs
    /// are that run with more rights than a user has.
    pub(super) programs: Vec<String>,
    /// The folder the folders of the users are in.
    pub(super) users: String,
    /// The folder of each user, with the SID of that user.
    pub(super) profiles: Vec<(String, String)>,
}

/// Where a folder is, as far as that decides what may be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    /// Among the folders of users.
    Open,
    /// Among programs. `direct`: right in the folder of them all, not in the
    /// folder of one of them.
    Programs { direct: bool },
}

/// A file or folder in the folder that is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) name: String,
    /// A file, and no link.
    pub(super) file: bool,
}

/// What is in the folder that is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Inside {
    /// The folder is not there yet.
    Missing,
    Empty,
    Entries(Vec<Entry>),
}

/// The names a file has that Windows runs or loads.
const PROGRAM_ENDINGS: [&str; 6] = [".exe", ".dll", ".com", ".scr", ".sys", ".msi"];

/// Names differ in case only.
fn key(path: &str) -> String {
    path.to_lowercase()
}

/// `path` below `root`, if it is in there or is `root` itself: its names.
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

/// Where `path` is, a full one in the plain spelling with the names the folders
/// have, or why no folder there is ever given to `asker`.
pub(super) fn place(path: &str, pc: &Pc, asker: &str) -> Result<Place, Never> {
    let names: Vec<&str> = match path.get(2..) {
        Some(rest) if rest.starts_with('\\') => rest.split('\\').skip(1).collect(),
        _ => return Err(Never::NotThisPc),
    };
    if names.iter().all(|name| name.is_empty()) {
        return Err(Never::Drive);
    }
    // What Windows keeps beside the folders of people on every drive.
    let first = key(names[0]);
    if first.starts_with('$') || ["system volume information", "recovery"].contains(&&*first) {
        return Err(Never::System);
    }
    if below(path, &pc.windows).is_some() {
        return Err(Never::System);
    }
    let mut found = Place::Open;
    for programs in &pc.programs {
        match below(path, programs).map(|names| names.len()) {
            Some(0) => return Err(Never::System),
            Some(depth) => found = Place::Programs { direct: depth == 1 },
            None => {}
        }
    }
    // The folder of a user can be anywhere, also among the programs.
    let mut own = false;
    for (folder, sid) in &pc.profiles {
        if below(path, folder).is_some() {
            if sid != asker {
                return Err(Never::OtherUser);
            }
            own = true;
        }
    }
    match below(path, &pc.users) {
        Some(names) if names.is_empty() => Err(Never::System),
        // Of all users, of none, or of one Windows does not know any more.
        Some(_) if !own => Err(Never::OtherUser),
        _ => Ok(found),
    }
}

/// Whether the folder may be given, and then whether the rights have to go down
/// into what is in it already.
pub(super) fn may_give(place: Place, inside: &Inside, what: Use) -> Result<bool, Never> {
    let among_programs = matches!(place, Place::Programs { .. });
    match inside {
        Inside::Missing | Inside::Empty => match place {
            // In the folder of another program a new one could be one that
            // program loads from, such as `app.exe.local`.
            Place::Programs { direct: false } => Err(Never::OthersFiles),
            _ => Ok(false),
        },
        Inside::Entries(entries) => {
            let given = what == Use::Import
                && holds_server(entries)
                && !(among_programs && entries.iter().any(is_program));
            if given {
                Ok(true)
            } else {
                Err(Never::OthersFiles)
            }
        }
    }
}

/// Whether these are the files of a Minecraft server, by their names alone: the
/// run with rights opens none of them.
fn holds_server(entries: &[Entry]) -> bool {
    entries.iter().any(|entry| {
        let name = key(&entry.name);
        entry.file
            && (["server.properties", "eula.txt", "user_jvm_args.txt"].contains(&&*name)
                || name.ends_with(".jar"))
    })
}

fn is_program(entry: &Entry) -> bool {
    let name = key(&entry.name);
    entry.file && PROGRAM_ENDINGS.iter().any(|ending| name.ends_with(ending))
}

/// Whether this is how Windows writes the SID of a user of this PC, of a domain or
/// of an account with Microsoft or at work: `S-1-5-21-` and four numbers, or
/// `S-1-12-1-` and four. Groups of a PC or a domain are written the same way, so
/// Windows is asked about it as well.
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

    const ME: &str = "S-1-5-21-1-2-3-1001";
    const OTHER: &str = "S-1-5-21-1-2-3-1002";

    fn pc() -> Pc {
        Pc {
            windows: r"C:\Windows".into(),
            programs: [
                r"C:\Program Files",
                r"C:\Program Files (x86)",
                r"C:\ProgramData",
            ]
            .map(String::from)
            .to_vec(),
            users: r"C:\Users".into(),
            profiles: vec![
                (r"C:\Users\me".into(), ME.into()),
                (r"C:\Users\other".into(), OTHER.into()),
                (r"D:\Homes\other".into(), OTHER.into()),
                (
                    r"C:\Windows\ServiceProfiles\LocalService".into(),
                    "S-1-5-19".into(),
                ),
            ],
        }
    }

    fn entries(names: &[&str]) -> Inside {
        let entry = |name: &&str| Entry {
            name: name.trim_end_matches('/').to_string(),
            file: !name.ends_with('/'),
        };
        Inside::Entries(names.iter().map(entry).collect())
    }

    #[test]
    fn what_windows_or_another_user_has_is_never_given() {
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
            (r"C:\$Recycle.Bin\new", Never::System),
            (r"D:\$RECYCLE.BIN", Never::System),
            (r"D:\System Volume Information\new", Never::System),
            (r"C:\Recovery\new", Never::System),
            (r"C:\Users\other", Never::OtherUser),
            (r"C:\Users\OTHER\Desktop\new", Never::OtherUser),
            (r"D:\Homes\other\new", Never::OtherUser),
            (r"D:\homes\Other", Never::OtherUser),
            (r"C:\Users\Public\new", Never::OtherUser),
            (r"C:\Users\Default\new", Never::OtherUser),
            (r"C:\Users\gone\new", Never::OtherUser),
            // Not a full path on a drive.
            ("", Never::NotThisPc),
            ("C:", Never::NotThisPc),
            ("C:new", Never::NotThisPc),
            (r"\\pc\share\new", Never::NotThisPc),
            (r"\new", Never::NotThisPc),
        ] {
            assert_eq!(place(path, &pc(), ME), Err(why), "{path}");
        }
    }

    #[test]
    fn a_name_that_only_begins_alike_is_another_folder() {
        for path in [
            r"C:\Windows.old\new",
            r"C:\Windows2",
            r"C:\Program Files2\new",
            r"C:\Users2\other\new",
            r"D:\Windows\new",
            r"D:\Users\other\new",
            r"D:\Program Files\app\new",
            r"C:\Recovery2",
            r"C:\servers",
            r"D:\게임\서버",
            r"C:\Users\me",
            r"C:\Users\me\Desktop\new",
            r"C:\Users\ME\new",
        ] {
            assert_eq!(place(path, &pc(), ME), Ok(Place::Open), "{path}");
        }
        // What is the folder of one user is that of another to the other.
        assert_eq!(
            place(r"C:\Users\me\new", &pc(), OTHER),
            Err(Never::OtherUser)
        );
        assert_eq!(place(r"D:\Homes\other\new", &pc(), OTHER), Ok(Place::Open));
    }

    #[test]
    fn among_programs_only_a_folder_beside_them_is_given() {
        for root in [
            r"C:\Program Files",
            r"C:\program files (X86)",
            r"C:\ProgramData",
        ] {
            let direct = Place::Programs { direct: true };
            let deeper = Place::Programs { direct: false };
            assert_eq!(place(&format!(r"{root}\oli"), &pc(), ME), Ok(direct));
            assert_eq!(place(&format!(r"{root}\app\oli"), &pc(), ME), Ok(deeper));
            assert_eq!(place(&format!(r"{root}\a\b\c"), &pc(), ME), Ok(deeper));
        }
        let direct = Place::Programs { direct: true };
        let deeper = Place::Programs { direct: false };
        for what in [Use::Servers, Use::Import, Use::Program, Use::Java] {
            for inside in [Inside::Missing, Inside::Empty] {
                assert_eq!(may_give(direct, &inside, what), Ok(false));
                assert_eq!(may_give(Place::Open, &inside, what), Ok(false));
                let told = may_give(deeper, &inside, what);
                assert_eq!(told, Err(Never::OthersFiles), "app.exe.local");
            }
        }
        // A server that is brought in can be anywhere in there, but not beside a
        // program.
        let server = entries(&["server.properties", "world/", "paper.jar"]);
        let program = entries(&["server.properties", "world/", "Launcher.EXE"]);
        let library = entries(&["server.jar", "helper.dll"]);
        let bundled = entries(&["server.jar", "java.exe/", "runtime/"]);
        for place in [direct, deeper] {
            assert_eq!(may_give(place, &server, Use::Import), Ok(true));
            assert_eq!(may_give(place, &bundled, Use::Import), Ok(true));
            for inside in [&program, &library] {
                let told = may_give(place, inside, Use::Import);
                assert_eq!(told, Err(Never::OthersFiles));
            }
        }
        // Among the folders of users a server may have a program beside it.
        assert_eq!(may_give(Place::Open, &program, Use::Import), Ok(true));
    }

    #[test]
    fn a_folder_with_files_is_given_only_where_a_server_is_brought_in() {
        let server = [
            &["server.properties"][..],
            &["EULA.TXT", "logs/"],
            &["Paper-1.21.JAR"],
            &["user_jvm_args.txt", "libraries/", "run.bat"],
        ];
        let other = [
            &["data.bin"][..],
            &["empty/"],
            // Folders of these names are no files of a server.
            &["server.properties/", "eula.txt/", "server.jar/"],
            &["server.properties.bak", "jar", "notes.txt"],
        ];
        for names in server {
            let inside = entries(names);
            assert_eq!(may_give(Place::Open, &inside, Use::Import), Ok(true));
            for what in Use::ALL.into_iter().filter(|what| *what != Use::Import) {
                let told = may_give(Place::Open, &inside, what);
                assert_eq!(told, Err(Never::OthersFiles), "{what:?} {names:?}");
            }
        }
        for names in other {
            for what in Use::ALL {
                let told = may_give(Place::Open, &entries(names), what);
                assert_eq!(told, Err(Never::OthersFiles), "{what:?} {names:?}");
            }
        }
    }

    #[test]
    fn only_the_sid_of_a_user_is_taken() {
        for sid in [
            ME,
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
