//! Rights for one folder. What the run with administrator rights does is tried
//! here without them, in temporary folders: a user may change the rights of what
//! is theirs. Windows is never asked to show its prompt.

use std::ffi::OsString;
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::null_mut;

use mcsm_core::elevated::answer;
use mcsm_core::paths::Paths;
use mcsm_core::rights::{Need, Never, Use, make_private, need};
use tempfile::TempDir;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, OWNER_SECURITY_INFORMATION,
    SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL,
};

const ALLOW: &str = "--allow-folder";
/// What the run ends with.
const GIVEN: i32 = 0;
const SYSTEM: i32 = 21;
const OTHER_USER: i32 = 22;
const OTHERS_FILES: i32 = 23;
const LINK: i32 = 24;
const FAILED: i32 = 26;
/// Reading, writing and deleting, and nothing about the rights themselves.
const MODIFY: &str = "0x1301bf";

/// A temporary folder by the names it really has.
fn temp() -> (TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let real = std::fs::canonicalize(temp.path()).unwrap();
    let plain = real.to_str().unwrap().trim_start_matches(r"\\?\");
    (temp, PathBuf::from(plain))
}

/// The SID of the user the tests run as.
fn me() -> String {
    let told = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .unwrap();
    let told = String::from_utf8_lossy(&told.stdout);
    let sid = told.trim().rsplit(',').next().unwrap();
    sid.trim_matches('"').to_string()
}

/// What the run with rights would end with.
fn run(what: &str, sid: &str, folder: &Path) -> i32 {
    let args = [ALLOW, what, sid, folder.to_str().unwrap()];
    answer(args.iter().map(OsString::from)).unwrap()
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The owner and the rights of what is at `path`, of a link itself.
fn rights_of(path: &Path) -> String {
    let file = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    rights_of_file(&file)
}

fn rights_of_file(file: &File) -> String {
    const PARTS: u32 = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let handle = file.as_raw_handle();
    let mut size = 0;
    let mut text = null_mut();
    // As the disk keeps them: `GetSecurityInfo` guesses which entries were taken
    // over from the folder above.
    // SAFETY: the handle is open, and the buffer is as large as Windows asked for.
    // The text ends in a zero and is freed once.
    unsafe {
        GetKernelObjectSecurity(handle, PARTS, null_mut(), 0, &mut size);
        let mut kept = vec![0u32; size.div_ceil(4) as usize];
        let descriptor = kept.as_mut_ptr().cast();
        assert_ne!(
            GetKernelObjectSecurity(handle, PARTS, descriptor, size, &mut size),
            0
        );
        let done = ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            PARTS,
            &mut text,
            null_mut(),
        );
        assert_ne!(done, 0);
        let length = (0..).take_while(|&at| *text.add(at) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        copy
    }
}

/// Makes a folder with exactly these rights.
fn folder_with(path: &Path, rights: &str) {
    let text: Vec<u16> = rights.encode_utf16().chain([0]).collect();
    let name = wide(path);
    let mut descriptor = null_mut();
    // SAFETY: both texts end in a zero, and the descriptor is freed once.
    unsafe {
        let parsed = ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        );
        assert_ne!(parsed, 0, "{rights}");
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        assert_ne!(CreateDirectoryW(name.as_ptr(), &attributes), 0);
        LocalFree(descriptor);
    }
}

fn junction(link: &Path, to: &Path) {
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// Has the owner of a file be unable to change its rights.
fn lock_rights(file: &Path) {
    let done = Command::new("icacls")
        .arg(file)
        .args(["/inheritance:r", "/grant:r", "*S-1-3-4:(RX)"])
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// The rights of everything below `root`, links not followed.
fn all_rights(root: &Path) -> Vec<(PathBuf, String)> {
    let mut all = vec![(root.to_path_buf(), rights_of(root))];
    let mut left = vec![root.to_path_buf()];
    while let Some(folder) = left.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            all.push((entry.path(), rights_of(&entry.path())));
            if entry.file_type().unwrap().is_dir() {
                left.push(entry.path());
            }
        }
    }
    all.sort();
    all
}

/// A folder with a server in it: files, a folder and files in that.
fn server(at: &Path) {
    std::fs::create_dir(at).unwrap();
    std::fs::write(at.join("server.properties"), "motd=a").unwrap();
    std::fs::write(at.join("server.jar"), "jar").unwrap();
    std::fs::create_dir_all(at.join("world").join("region")).unwrap();
    std::fs::write(at.join("world").join("level.dat"), "level").unwrap();
    std::fs::write(at.join("world").join("region").join("r.0.0.mca"), "r").unwrap();
}

/// The entry the run adds for `sid` to what was in a folder already, and to the
/// folder itself.
fn handed_down(sid: &str, folder: bool) -> String {
    if folder {
        format!("(A;OICIID;{MODIFY};;;{sid})")
    } else {
        format!("(A;ID;{MODIFY};;;{sid})")
    }
}

#[test]
fn what_belongs_to_windows_or_to_somebody_else_is_never_given() {
    let (_temp, root) = temp();
    let paths = Paths::with_roots(&root.join("home"), &root.join("local"));
    let var = |name: &str| PathBuf::from(std::env::var_os(name).unwrap());
    let windows = var("SystemRoot");
    let programs = var("ProgramFiles");
    let drive: PathBuf = windows.ancestors().last().unwrap().into();
    let text = |path: &Path| path.to_str().unwrap().to_string();
    let me = me();
    let me = me.as_str();

    // Before anything is tried there, and also if it could be written to.
    for (path, why) in [
        (text(&drive), Never::Drive),
        (text(&windows), Never::System),
        (text(&windows.join("new")), Never::System),
        (text(&windows.join("System32").join("new")), Never::System),
        (text(&programs), Never::System),
        (text(&var("ProgramData")), Never::System),
        (text(var("PUBLIC").parent().unwrap()), Never::System),
        // In other spellings.
        (text(&windows).to_uppercase(), Never::System),
        (text(&windows).to_lowercase() + r"\NEW", Never::System),
        (text(&windows) + ".", Never::System),
        (text(&windows) + r"\", Never::System),
        (text(&windows) + r"\.\new", Never::System),
        (text(&windows) + r"\System32\..\new", Never::System),
        (format!(r"\\?\{}", text(&windows)), Never::System),
        (format!(r"\\?\{}\new", text(&windows)), Never::System),
        (text(&drive).replace('\\', "/"), Never::Drive),
        (format!(r"\\?\{}", text(&drive)), Never::Drive),
    ] {
        for what in [Use::Servers, Use::Import, Use::Program] {
            let told = need(&paths, Path::new(&path), what);
            assert_eq!(told, Need::Never(why), "{path}");
        }
    }
    // By its short name it is the same folder.
    let short = programs.to_str().unwrap().to_uppercase();
    let short = short.replace("PROGRAM FILES", "PROGRA~1");
    if std::fs::canonicalize(&short).is_ok_and(|real| real.ends_with("Program Files")) {
        let told = need(&paths, Path::new(&short), Use::Servers);
        assert_eq!(told, Need::Never(Never::System));
        // The run takes one spelling only.
        assert_eq!(run("servers", me, &Path::new(&short).join("new")), LINK);
    }

    // The run says the same, whoever starts it.
    for (path, code) in [
        (windows.clone(), SYSTEM),
        (windows.join("new"), SYSTEM),
        (
            PathBuf::from(text(&windows).to_uppercase()).join("new"),
            SYSTEM,
        ),
        (programs.clone(), SYSTEM),
        (var("ProgramData"), SYSTEM),
        (var("PUBLIC").parent().unwrap().to_path_buf(), SYSTEM),
        // Nobody's own folder, and one in it.
        (var("PUBLIC"), OTHER_USER),
        (var("PUBLIC").join("new"), OTHER_USER),
        (
            var("PUBLIC").with_file_name("Default").join("new"),
            OTHER_USER,
        ),
        (
            var("PUBLIC")
                .with_file_name("nobody of this pc")
                .join("new"),
            OTHER_USER,
        ),
        // Only a folder right in it, not one in the folder of another program.
        (programs.join("Common Files").join("new"), OTHERS_FILES),
        (
            var("ProgramData").join("Microsoft").join("new"),
            OTHERS_FILES,
        ),
    ] {
        for what in ["servers", "import", "program"] {
            assert_eq!(run(what, me, &path), code, "{}", path.display());
        }
        assert!(!path.ends_with("new") || !path.exists());
    }
}

#[test]
fn a_folder_with_files_of_another_program_is_not_given_but_a_new_one_in_it_is() {
    let (_temp, root) = temp();
    let me = me();
    let me = me.as_str();
    let other = root.join("other program");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("data.bin"), "data").unwrap();
    std::fs::create_dir(other.join("empty")).unwrap();
    let before = all_rights(&other);

    for what in [
        "servers", "import", "backups", "java", "cache", "program", "games",
    ] {
        assert_eq!(run(what, me, &other), OTHERS_FILES, "{what}");
        // A file is no folder to give.
        assert_eq!(run(what, me, &other.join("data.bin")), OTHERS_FILES);
    }
    assert_eq!(all_rights(&other), before);

    let new = other.join("oli server manager");
    assert_eq!(run("servers", me, &new), GIVEN);
    assert!(new.is_dir());
    // And one that is there and empty.
    assert_eq!(run("backups", me, &other.join("empty")), GIVEN);
    let changed: Vec<_> = all_rights(&other)
        .into_iter()
        .filter(|entry| !before.contains(entry))
        .map(|(path, _)| path)
        .collect();
    assert_eq!(changed, [other.join("empty"), new]);

    // A server is given where one is brought in, and nowhere else.
    let brought = root.join("brought");
    server(&brought);
    assert_eq!(run("servers", me, &brought), OTHERS_FILES);
    assert_eq!(run("import", me, &brought), GIVEN);
}

#[test]
fn rights_are_added_and_nothing_that_was_there_goes() {
    let (_temp, root) = temp();
    let me = me();
    let me = me.as_str();
    let entry = format!("(A;OICI;{MODIFY};;;{me})");

    // One that takes over what the folder above lets in, as most do.
    let plain = root.join("plain");
    std::fs::create_dir(&plain).unwrap();
    // One with a refusal of its own, which goes before all that is allowed.
    let own = root.join("own");
    folder_with(
        &own,
        &format!("D:P(D;OICI;0x2;;;BG)(A;OICI;FA;;;SY)(A;;0x1200a9;;;BU)(A;OICI;FA;;;{me})"),
    );
    // And one that is not closed to what the folder above lets in.
    let both = root.join("both");
    folder_with(
        &both,
        &format!("D:(D;;0x2;;;BG)(A;OICI;0x1200a9;;;BU)(A;OICI;FA;;;{me})"),
    );

    for folder in [&plain, &own, &both] {
        let before = rights_of(folder);
        assert!(!before.contains(&entry), "{before}");
        assert_eq!(run("servers", me, folder), GIVEN);
        let after = rights_of(folder);
        // The one entry more, and all the rest letter by letter.
        assert_eq!(after.replacen(&entry, "", 1), before, "{after}");
        // After the folder's own entries and before those it takes over.
        let at = after.find(&entry).unwrap();
        assert!(!after[..at].contains("ID;"), "{after}");
        let inherited = after[at + entry.len()..].matches('(').count();
        assert_eq!(inherited, after.matches("ID;").count(), "{after}");

        // What is made in it from now on is the user's to change.
        std::fs::write(folder.join("a.txt"), "a").unwrap();
        let inside = rights_of(&folder.join("a.txt"));
        assert!(inside.contains(&format!(";{MODIFY};;;{me})")), "{inside}");
        std::fs::remove_file(folder.join("a.txt")).unwrap();

        // Asked for once more, nothing is added twice.
        assert_eq!(run("servers", me, folder), GIVEN);
        assert_eq!(rights_of(folder), after);
    }
}

#[test]
fn what_a_junction_inside_points_to_stays_as_it_was() {
    let (_temp, root) = temp();
    let me = me();
    let me = me.as_str();
    let outside = root.join("outside");
    std::fs::create_dir_all(outside.join("deep")).unwrap();
    std::fs::write(outside.join("theirs.txt"), "theirs").unwrap();
    std::fs::write(outside.join("deep").join("more.txt"), "more").unwrap();
    std::fs::write(root.join("linked.txt"), "linked").unwrap();

    let brought = root.join("brought");
    server(&brought);
    junction(&brought.join("plugins"), &outside);
    junction(
        &brought.join("world").join("backups"),
        &outside.join("deep"),
    );
    // A second name of a file that is elsewhere too.
    let second = brought.join("world").join("linked.txt");
    std::fs::hard_link(root.join("linked.txt"), &second).unwrap();
    let links = [
        brought.join("plugins"),
        brought.join("world").join("backups"),
        second,
    ];

    let outside_before = all_rights(&outside);
    let linked_before = rights_of(&root.join("linked.txt"));
    let before = all_rights(&brought);
    // Of the server, the junctions and the second name; nothing through them.
    assert_eq!(before.len(), 10);

    assert_eq!(run("import", me, &brought), GIVEN);

    assert_eq!(all_rights(&outside), outside_before);
    assert_eq!(rights_of(&root.join("linked.txt")), linked_before);
    for ((path, was), (_, is)) in before.iter().zip(all_rights(&brought)) {
        if links.contains(path) {
            assert_eq!(&is, was, "{}", path.display());
        } else if *path == brought {
            assert!(is.contains(&format!("(A;OICI;{MODIFY};;;{me})")), "{is}");
        } else {
            let entry = handed_down(me, path.is_dir());
            assert_eq!(is.replacen(&entry, "", 1), *was, "{}", path.display());
            assert!(is.ends_with(&entry), "{is}");
        }
    }
}

#[test]
fn a_folder_that_was_exchanged_meanwhile_is_not_given() {
    let (_temp, root) = temp();
    let me = me();
    let me = me.as_str();
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let before = rights_of(&elsewhere);
    let home = root.join("home");
    std::fs::create_dir(&home).unwrap();

    // It was not there, or empty, when the user was asked. Now it leads elsewhere.
    let chosen = home.join("servers");
    junction(&chosen, &elsewhere);
    for what in ["servers", "import"] {
        assert_eq!(run(what, me, &chosen), LINK);
        assert_eq!(run(what, me, &chosen.join("new")), LINK);
    }
    std::fs::remove_dir(&chosen).unwrap();

    // Or the folder above it does.
    std::fs::create_dir(elsewhere.join("servers")).unwrap();
    let inside = rights_of(&elsewhere.join("servers"));
    std::fs::remove_dir(&home).unwrap();
    junction(&home, &elsewhere);
    assert_eq!(run("servers", me, &chosen), LINK);
    assert_eq!(run("servers", me, &home.join("new")), LINK);
    assert_eq!(rights_of(&elsewhere.join("servers")), inside);
    std::fs::remove_dir(&home).unwrap();
    std::fs::remove_dir(elsewhere.join("servers")).unwrap();

    // Or it is another folder by now, with the files of someone.
    std::fs::create_dir_all(&chosen).unwrap();
    std::fs::write(chosen.join("theirs.txt"), "theirs").unwrap();
    let theirs = all_rights(&chosen);
    assert_eq!(run("servers", me, &chosen), OTHERS_FILES);
    assert_eq!(all_rights(&chosen), theirs);

    assert_eq!(rights_of(&elsewhere), before);
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn a_failure_gives_back_the_rights_and_takes_a_new_folder_away() {
    let (_temp, root) = temp();
    let me = me();
    let me = me.as_str();
    let brought = root.join("brought");
    server(&brought);
    for at in 0..20 {
        std::fs::write(brought.join(format!("mod-{at}.jar")), "mod").unwrap();
    }
    // Whichever way the run goes through the folder, one of them is in its way
    // after some of the rest.
    let stuck = [
        brought.join("a-first.txt"),
        brought.join("world").join("region").join("stuck.mca"),
        brought.join("zz-last.txt"),
    ];
    for file in &stuck {
        std::fs::write(file, "stuck").unwrap();
        lock_rights(file);
    }
    let before = all_rights(&brought);

    assert_eq!(run("import", me, &brought), FAILED);

    assert_eq!(all_rights(&brought), before);

    // A new folder is not left there by a run that gives nothing: nobody of this
    // PC is asked for here. That one goes again which was made is tried beside
    // the code, where a run can be stopped half way.
    let taken = root.join("taken");
    assert_eq!(run("servers", "S-1-5-21-1-2-3-1001", &taken), FAILED);
    assert!(!taken.exists());
}

#[test]
fn a_new_folder_lets_in_this_user_and_administrators_only() {
    let (_temp, root) = temp();
    let me = me();
    let me = me.as_str();
    let only = |rights: &str, user: &str| {
        let wanted = format!("D:P(A;OICI;{user};;;{me})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        assert!(
            rights.replace("D:PAI", "D:P").ends_with(&wanted),
            "{rights}"
        );
    };

    // Made by the run with rights, in a folder that others may write to as well.
    let shared = root.join("shared");
    folder_with(
        &shared,
        &format!("D:P(A;OICI;FA;;;{me})(A;OICI;0x1301bf;;;AU)"),
    );
    let given = shared.join("servers");
    assert_eq!(run("servers", me, &given), GIVEN);
    only(&rights_of(&given), MODIFY);
    std::fs::create_dir(given.join("world")).unwrap();
    std::fs::write(given.join("world").join("level.dat"), "level").unwrap();
    let inside = rights_of(&given.join("world").join("level.dat"));
    assert_eq!(inside.matches('(').count(), 3, "{inside}");
    assert!(inside.contains(&handed_down(me, false)), "{inside}");
    assert!(!inside.contains("AU"), "{inside}");

    // Made by the app itself, where that needs no rights.
    let own = shared.join("own");
    make_private(&own).unwrap();
    let rights = rights_of(&own);
    only(&rights, "FA");
    assert!(rights.starts_with(&format!("O:{me}")), "{rights}");
    // Never one that is there: someone else can have made it.
    assert!(make_private(&own).is_err());
    assert!(make_private(&given).is_err());
    only(&rights_of(&given), MODIFY);
}

#[test]
fn every_part_of_the_arguments_is_checked() {
    let (_temp, root) = temp();
    let me = me();
    let me = me.as_str();
    let folder = root.join("new");
    let path = folder.to_str().unwrap();
    let told = |args: &[&str]| answer(args.iter().map(OsString::from));
    let refused = |args: &[&str]| {
        let given: Vec<&str> = [ALLOW].iter().chain(args).copied().collect();
        assert_eq!(told(&given), Some(FAILED), "{args:?}");
        assert!(!folder.exists(), "{args:?}");
    };

    // Any other start of the app is left alone.
    for args in [
        &[][..],
        &["--demo"],
        &["--allow"],
        &["--allow-folder-"],
        &["--ALLOW-FOLDER", "servers", me, path],
        &["--tray", ALLOW, "servers", me, path],
    ] {
        assert_eq!(told(args), None, "{args:?}");
    }

    refused(&[]);
    refused(&["servers"]);
    refused(&["servers", me]);
    refused(&["servers", me, path, "more"]);
    refused(&["servers", me, path, path]);
    refused(&["servers", me, path, ALLOW, "servers", me, path]);
    refused(&[me, "servers", path]);
    refused(&["servers", path, me]);
    for what in [
        "", "server", "Servers", "SERVERS", "servers ", "all", "*", "0", "--demo",
    ] {
        refused(&[what, me, path]);
    }
    let lower = me.to_lowercase();
    let spaced = format!(" {me}");
    let longer = format!("{me}-1");
    let shorter = me.rsplit_once('-').unwrap().0;
    for sid in [
        "",
        "me",
        // Everyone, groups, services and the like.
        "S-1-1-0",
        "S-1-5-11",
        "S-1-5-18",
        "S-1-5-32-544",
        "S-1-5-32-545",
        "S-1-3-4",
        "S-1-15-2-1",
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
        "WD",
        "BA",
        "BU",
        "SY",
        // Groups of a domain or of this PC have the shape of a user.
        "S-1-5-21-1-2-3-512",
        "S-1-5-21-1-2-3-513",
        // No such user.
        "S-1-5-21-1-2-3-1001",
        "S-1-12-1-1-2-3-4",
        // Not as Windows writes it.
        lower.as_str(),
        spaced.as_str(),
        longer.as_str(),
        shorter,
        "S-1-5-21-01-2-3-1001",
        "S-1-5-21-1-2-3-0x3e9",
        "S-1-5-21-1-2-3-4294967296",
        "S-1-5-21--2-3-1001",
        "S-1-5-21-1-2-3-1001-",
        "S-1-12-1-1-2-3",
    ] {
        refused(&["servers", sid, path]);
    }
    let name = folder.file_name().unwrap().to_str().unwrap();
    let above = root.to_str().unwrap();
    for path in [
        "",
        name,
        &format!(r"..\{name}"),
        &path[2..],
        &path.replacen('\\', "", 1),
        &path.replace('\\', "/"),
        &format!(r"{path}\"),
        &format!("{path}."),
        &format!("{path} "),
        &format!(r"{above}\.\{name}"),
        &format!(r"{above}\x\..\{name}"),
        &format!(r"{above}\\{name}"),
        &format!(r"{path}:stream"),
        &format!(r"{above}\a*b"),
        &format!(r#"{above}\a"b"#),
        &format!("{above}\\a\nb"),
        &format!(r"\\?\{path}"),
        &format!(r"\\.\{path}"),
        &format!(r"\\localhost\{}", path.replacen(':', "$", 1)),
    ] {
        refused(&["servers", me, path]);
    }

    assert_eq!(told(&[ALLOW, "servers", me, path]), Some(GIVEN));
    assert!(folder.is_dir());
}
