use std::cell::Cell;

use super::*;
use crate::elevated::place::resolved;
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
};

use crate::install::private::tests::junction;

fn me() -> String {
    own_sid().unwrap()
}

/// A temporary folder by the names it really has.
fn temp() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let real = resolved(temp.path()).unwrap();
    (temp, real)
}

/// The owner and the rights of what is at `path`, a link itself, as they are
/// kept.
fn access_of(path: &Path) -> String {
    let file = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    let kept = Kept::of(&file).unwrap();
    let mut text = null_mut();
    // SAFETY: the descriptor is valid. Windows makes the text, which ends in a
    // zero and is freed once.
    unsafe {
        check(ConvertSecurityDescriptorToStringSecurityDescriptorW(
            kept.get(),
            SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut text,
            null_mut(),
        ))
        .unwrap();
        let length = (0..).take_while(|&at| *text.add(at) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        copy
    }
}

fn ask<'a>(path: &'a Path, what: Use, sid: &'a str) -> Ask<'a> {
    Ask { path, what, sid }
}

/// A folder with a server in it, of eight pieces.
fn server(at: &Path) {
    std::fs::create_dir(at).unwrap();
    std::fs::write(at.join("server.properties"), "motd=a").unwrap();
    std::fs::write(at.join("server.jar"), "jar").unwrap();
    std::fs::create_dir_all(at.join("world").join("region")).unwrap();
    std::fs::write(at.join("world").join("level.dat"), "level").unwrap();
    std::fs::write(at.join("world").join("region").join("r.0.0.mca"), "r").unwrap();
    std::fs::create_dir(at.join("mods")).unwrap();
    std::fs::write(at.join("mods").join("a.jar"), "a").unwrap();
}

/// The rights of everything below `root`, links not followed.
fn all_rights(root: &Path) -> Vec<(PathBuf, String)> {
    let mut all = vec![(root.to_path_buf(), access_of(root))];
    let mut left = vec![root.to_path_buf()];
    while let Some(folder) = left.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            all.push((entry.path(), access_of(&entry.path())));
            if entry.file_type().unwrap().is_dir() {
                left.push(entry.path());
            }
        }
    }
    all.sort();
    all
}

#[test]
fn nothing_can_be_exchanged_once_it_was_looked_at() {
    let (_temp, root) = temp();
    let me = me();
    let home = root.join("home");
    let there = home.join("there");
    std::fs::create_dir_all(&there).unwrap();
    let brought = home.join("brought");
    server(&brought);
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();

    for (folder, what) in [
        (there.clone(), Use::Servers),
        (home.join("new"), Use::Servers),
        (brought.clone(), Use::Import),
    ] {
        let mut tried = 0;
        let mut step = |step: Step, at: &Path| {
            if step == Step::Held {
                assert_eq!(at, folder);
                // Neither the folder nor one above it gives way to another.
                for held in folder.ancestors().take_while(|held| *held != root) {
                    if held.exists() {
                        let aside = root.join("aside");
                        assert!(std::fs::rename(held, &aside).is_err(), "{held:?}");
                        assert!(std::fs::remove_dir(held).is_err(), "{held:?}");
                        tried += 1;
                    }
                }
            } else if step == Step::Piece && at.is_dir() {
                // Nor a folder in it, while what is in that is gone through.
                let above = at.parent().unwrap();
                assert!(std::fs::rename(above, root.join("aside")).is_err());
                tried += 1;
            }
            true
        };
        assert_eq!(give(&ask(&folder, what, &me), &|| false, &mut step), Ok(()));
        assert!(tried >= 1, "{folder:?}");
    }
    assert!(home.join("new").is_dir());
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn a_piece_that_was_made_a_link_meanwhile_is_left_alone() {
    let (_temp, root) = temp();
    let me = me();
    let outside = root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("theirs.txt"), "theirs").unwrap();
    let before = all_rights(&outside);
    let brought = root.join("brought");
    server(&brought);
    std::fs::create_dir(brought.join("plugins")).unwrap();

    // Once the names in the folder were read.
    let mut step = |step: Step, at: &Path| {
        if step == Step::Piece && at.ends_with("plugins") && !is_link_at(at) {
            std::fs::remove_dir(at).unwrap();
            junction(at, &outside);
        }
        true
    };
    let went = give(&ask(&brought, Use::Import, &me), &|| false, &mut step);

    assert_eq!(went, Ok(()));
    assert!(is_link_at(&brought.join("plugins")));
    assert_eq!(all_rights(&outside), before);
}

fn is_link_at(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| is_link(&found))
}

#[test]
fn a_new_folder_goes_again_if_the_run_fails() {
    let (_temp, root) = temp();
    let me = me();
    let new = root.join("new");
    let mut made = false;
    let mut step = |step: Step, at: &Path| {
        made |= step == Step::Made && at.is_dir();
        step != Step::Made
    };
    let went = give(&ask(&new, Use::Servers, &me), &|| false, &mut step);
    assert_eq!(went, Err(Stop::Failed));
    assert!(made);
    assert!(!new.exists());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);

    // And never one that someone put there while Windows asked.
    let step = |step: Step, at: &Path| {
        if step == Step::Held {
            std::fs::create_dir(at).unwrap();
            std::fs::write(at.join("theirs.txt"), "theirs").unwrap();
        }
        true
    };
    let before_rights = Cell::new(String::new());
    let went = give(&ask(&new, Use::Servers, &me), &|| false, &mut |at, path| {
        let go_on = step(at, path);
        before_rights.set(access_of(path));
        go_on
    });
    assert_eq!(went, Err(Stop::Failed));
    assert!(new.join("theirs.txt").is_file());
    assert_eq!(access_of(&new), before_rights.take());
}

#[test]
fn every_piece_that_fails_leaves_the_rights_as_they_were() {
    let (_temp, root) = temp();
    let me = me();
    let brought = root.join("brought");
    server(&brought);
    let before = all_rights(&brought);
    assert_eq!(before.len(), 9);

    // At a piece that cannot be gone through, and when the time is over.
    for by_time in [false, true] {
        for stops_at in 0..8 {
            let seen = Cell::new(0);
            let late = || by_time && seen.get() >= stops_at;
            let mut step = |step: Step, _: &Path| {
                if step == Step::Piece {
                    seen.set(seen.get() + 1);
                }
                by_time || seen.get() <= stops_at
            };
            let went = give(&ask(&brought, Use::Import, &me), &late, &mut step);
            assert_eq!(went, Err(Stop::Failed), "{by_time} {stops_at}");
            assert_eq!(all_rights(&brought), before, "{by_time} {stops_at}");
        }
    }

    let went = give(&ask(&brought, Use::Import, &me), &|| false, &mut |_, _| {
        true
    });
    assert_eq!(went, Ok(()));
    let after = all_rights(&brought);
    for ((path, was), (_, is)) in before.iter().zip(&after) {
        assert_ne!(was, is, "{path:?}");
    }
    // Asked for again, nothing is added twice.
    let went = give(&ask(&brought, Use::Import, &me), &|| false, &mut |_, _| {
        true
    });
    assert_eq!(went, Ok(()));
    assert_eq!(all_rights(&brought), after);
}

#[test]
fn only_who_could_do_anything_anyway_is_trusted_as_the_owner() {
    let me = me();
    let asker = Sid::parse(&me).unwrap();
    let other = Sid::parse("S-1-5-21-1-2-3-1002").unwrap();
    let owned_by = |owner: &str, asker: &Sid, empty: bool| {
        let owner = Sid::parse(owner).unwrap();
        is_trusted(owner.0, asker, empty)
    };
    for empty in [false, true] {
        for owner in [me.as_str(), "S-1-5-18", "S-1-5-32-544", INSTALLER] {
            assert!(owned_by(owner, &asker, empty), "{owner}");
        }
        for owner in [
            "S-1-5-21-1-2-3-1002",
            "S-1-5-21-1-2-3-500",
            "S-1-1-0",
            "S-1-5-11",
            "S-1-5-32-545",
            "S-1-5-32-547",
            "S-1-5-19",
            "S-1-3-0",
        ] {
            assert!(!owned_by(owner, &asker, empty), "{owner}");
        }
    }
    // The account this runs as, where it agreed for another user: only of a
    // folder with nothing in it.
    assert!(owned_by(&me, &other, true));
    assert!(!owned_by(&me, &other, false));
}

#[test]
fn only_a_user_with_a_folder_on_this_pc_is_given_anything() {
    let (_temp, root) = temp();
    let me = me();
    assert!(Sid::parse(&me).unwrap().is_user());
    for sid in [
        "S-1-5-32-544",
        "S-1-5-32-545",
        "S-1-1-0",
        "S-1-5-18",
        "S-1-5-11",
    ] {
        assert!(!Sid::parse(sid).unwrap().is_user(), "{sid}");
    }
    assert!(Sid::parse("S-1-5-21-1-2-3").is_some());
    assert!(Sid::parse("nobody").is_none());

    let new = root.join("new");
    for sid in [
        "S-1-5-21-1-2-3-1001",
        "S-1-5-21-1-2-3-512",
        "S-1-5-32-544",
        "S-1-5-18",
        "S-1-1-0",
        "BA",
        "",
    ] {
        let went = give(&ask(&new, Use::Servers, sid), &|| false, &mut |_, _| true);
        assert_eq!(went, Err(Stop::Failed), "{sid}");
        assert!(!new.exists());
    }
}

#[test]
fn windows_says_which_folders_are_its_own_and_whose_the_others_are() {
    let pc = this_pc().unwrap();
    let var = |name: &str| std::env::var(name).unwrap().to_lowercase();
    assert_eq!(pc.windows.to_lowercase(), var("SystemRoot"));
    assert_eq!(pc.programs.len(), 3);
    assert!(
        pc.programs
            .iter()
            .any(|folder| folder.to_lowercase() == var("ProgramData"))
    );
    let me = me();
    let own: Vec<_> = pc.profiles.iter().filter(|(_, sid)| *sid == me).collect();
    assert_eq!(own.len(), 1);
    assert!(
        Path::new(&own[0].0).starts_with(&pc.users),
        "not below the users' folder"
    );
    // Those of Windows' own accounts are in its folder.
    let system = pc
        .profiles
        .iter()
        .find(|(_, sid)| sid == "S-1-5-18")
        .unwrap();
    assert!(
        system
            .0
            .to_lowercase()
            .starts_with(&pc.windows.to_lowercase())
    );
    assert!(pc.profiles.iter().all(|(folder, _)| !folder.contains('%')));
}

#[test]
fn only_the_names_windows_writes_into_a_folder_of_a_user_are_replaced() {
    let windows = r"D:\WinNT";
    for (kept, path) in [
        (r"C:\Users\me", Some(r"C:\Users\me")),
        (r"C:\Users\me\", Some(r"C:\Users\me")),
        (r"%SystemDrive%\Users\me", Some(r"D:\Users\me")),
        (
            r"%systemroot%\ServiceProfiles\x",
            Some(r"D:\WinNT\ServiceProfiles\x"),
        ),
        (r"%SYSTEMROOT%\%SystemRoot%", Some(r"D:\WinNT\D:\WinNT")),
        (r"%USERPROFILE%\me", None),
        (r"%SystemRoot\me", None),
        (r"C:\Users\100%", None),
    ] {
        assert_eq!(profile_path(kept, windows).as_deref(), path, "{kept}");
    }
}

/// How long a large server takes, to set the time the run is given against. It
/// makes ten thousand files, so it is run by hand:
/// `cargo test -p mcsm-core --lib a_large_folder -- --ignored --nocapture`.
#[test]
#[ignore = "makes ten thousand files"]
fn a_large_folder_is_gone_through_well_within_the_time() {
    let (_temp, root) = temp();
    let me = me();
    let brought = root.join("brought");
    std::fs::create_dir(&brought).unwrap();
    std::fs::write(brought.join("server.properties"), "motd=a").unwrap();
    for folder in 0..100 {
        let folder = brought.join(format!("region-{folder}"));
        std::fs::create_dir(&folder).unwrap();
        for file in 0..100 {
            std::fs::write(folder.join(format!("r.{file}.mca")), "r").unwrap();
        }
    }
    let start = std::time::Instant::now();
    let went = give(&ask(&brought, Use::Import, &me), &|| false, &mut |_, _| {
        true
    });
    let took = start.elapsed();
    assert_eq!(went, Ok(()));
    println!("10,101 pieces in {took:?}");
    // A tenth of what a hundred thousand may take.
    assert!(took < std::time::Duration::from_secs(12), "{took:?}");
}
