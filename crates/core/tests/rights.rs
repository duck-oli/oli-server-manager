//! Rights for one folder, as far as that can be tried from outside of the core:
//! what the run with administrator rights is started with, and what needs no
//! rights. The run only gives a folder right on a drive or among the programs,
//! so what it does there is tried beside the code, on a made-up PC in a temporary
//! folder. Windows is never asked to show its prompt.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

use mcsm_core::elevated::answer;
use mcsm_core::paths::Paths;
use mcsm_core::rights::{Need, Use, make_private, need};
use tempfile::TempDir;

const ALLOW: &str = "--allow-folder";
/// What the run ends with.
const FAILED: i32 = 26;
const DEEPER: i32 = 27;

/// A temporary folder by the names it really has.
fn temp() -> (TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let real = std::fs::canonicalize(temp.path()).unwrap();
    let text = real.to_str().unwrap();
    // Of a share too: with only `\\?\` gone it would be a place in the checkout.
    let plain = PathBuf::from(
        text.replacen(r"\\?\UNC\", r"\\", 1)
            .trim_start_matches(r"\\?\"),
    );
    (temp, plain)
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

#[test]
fn a_folder_the_user_can_write_to_needs_nothing_and_a_new_one_can_be_private() {
    let (_temp, root) = temp();
    let paths = Paths::with_roots(&root.join("home"), &root.join("local"));
    for folder in [
        root.clone(),
        root.join("new"),
        root.join("new").join("deeper"),
    ] {
        assert_eq!(need(&paths, &folder, Use::Servers), Need::Nothing);
    }
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);

    // Made by the app itself, as right below a drive, where that needs no rights.
    let own = root.join("own");
    make_private(&own).unwrap();
    std::fs::write(own.join("a.txt"), "a").unwrap();
    let told = Command::new("icacls").arg(&own).output().unwrap();
    let told = String::from_utf8_lossy(&told.stdout);
    // This user, SYSTEM and administrators, and nobody else.
    let lines = told.lines().filter(|line| line.contains(":(")).count();
    assert_eq!(lines, 3, "{told}");
    assert!(told.contains("SYSTEM:(OI)(CI)(F)"), "{told}");
    // Never one that is there: someone else can have made it.
    assert!(make_private(&own).is_err());
    assert!(own.join("a.txt").is_file());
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
        &["--ALLOW-FOLDER", "servers", me, "new", path],
        &["--tray", ALLOW, "servers", me, "new", path],
    ] {
        assert_eq!(told(args), None, "{args:?}");
    }

    refused(&[]);
    refused(&["servers"]);
    refused(&["servers", me]);
    refused(&["servers", me, "new"]);
    // Without what the app saw, as an older app would ask.
    refused(&["servers", me, path]);
    refused(&["servers", me, "new", path, "more"]);
    refused(&["servers", me, "new", path, path]);
    refused(&[
        "servers", me, "new", path, ALLOW, "servers", me, "new", path,
    ]);
    refused(&[me, "servers", "new", path]);
    refused(&["servers", "new", me, path]);
    refused(&["servers", me, path, "new"]);
    for seen in ["", "New", "there", "1-2", "0000000g-0000000000000001"] {
        refused(&["servers", me, seen, path]);
    }
    for what in [
        "", "server", "Servers", "SERVERS", "servers ", "all", "*", "0", "--demo",
    ] {
        refused(&[what, me, "new", path]);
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
        refused(&["servers", sid, "new", path]);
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
        // Names Windows reads as a device, and more than a path may have.
        &format!(r"{above}\con"),
        &format!(r"{above}\NUL.txt"),
        &format!(r"{above}\com1\{name}"),
        &format!(r"{above}\{}", "a".repeat(260)),
        &format!(r"{above}{}", r"\long name".repeat(30)),
    ] {
        refused(&["servers", me, "new", path]);
    }

    // With every part as it should be, the run looks at the folder: one in a
    // temporary folder is not right on a drive, and so is not to be had.
    for what in [
        "servers", "import", "backups", "java", "cache", "program", "games",
    ] {
        assert_eq!(told(&[ALLOW, what, me, "new", path]), Some(DEEPER));
        let seen = "0000abcd-0000000000000001";
        assert_eq!(told(&[ALLOW, what, me, seen, path]), Some(DEEPER));
    }
    assert!(!folder.exists());
}
