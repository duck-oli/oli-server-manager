use std::path::PathBuf;

use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_DEFAULTED,
};

use super::*;
use crate::elevated::place::resolved;
use crate::files::handles::identity;
use crate::install::private::create;
use crate::install::private::tests::junction;
use crate::rights::list::MODIFY;

fn me() -> String {
    own_sid().unwrap()
}

/// A PC that is none, in a temporary folder: a folder that stands for a drive,
/// with what Windows has on one.
struct MadeUp {
    _temp: tempfile::TempDir,
    root: PathBuf,
    drive: PathBuf,
    programs: PathBuf,
    pc: Pc,
}

fn made_up() -> MadeUp {
    let temp = tempfile::tempdir().unwrap();
    let root = resolved(temp.path()).unwrap();
    let drive = root.join("drive");
    for folder in [
        r"Windows\System32",
        r"Program Files\Other",
        "Program Files (x86)",
        "ProgramData",
        r"Users\me",
    ] {
        std::fs::create_dir_all(drive.join(folder)).unwrap();
    }
    std::fs::write(drive.join(r"Program Files\Other\theirs.dll"), "theirs").unwrap();
    let text = |name: &str| drive.join(name).to_str().unwrap().to_string();
    let pc = Pc {
        windows: text("Windows"),
        own: [
            "Program Files",
            "Program Files (x86)",
            "ProgramData",
            "Users",
        ]
        .map(text)
        .to_vec(),
        parents: vec![text(""), text("Program Files"), text("Program Files (x86)")],
        profiles: Some(Vec::new()),
        // The tests have no rights: the folder is theirs, and they are in it, so
        // that they can put something into it where a test needs that.
        making: format!(
            "O:{0}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{0})",
            me()
        ),
    };
    MadeUp {
        programs: drive.join("Program Files"),
        _temp: temp,
        root,
        drive,
        pc,
    }
}

/// How Windows writes these parts of a descriptor.
fn text_of(access: PSECURITY_DESCRIPTOR, parts: u32) -> Option<String> {
    let mut text = null_mut();
    // SAFETY: the descriptor is valid. Windows makes the text, which ends in a
    // zero and is freed by `taken_text`.
    unsafe {
        check(ConvertSecurityDescriptorToStringSecurityDescriptorW(
            access,
            SDDL_REVISION_1,
            parts,
            &mut text,
            null_mut(),
        ))
        .ok()?;
        Some(taken_text(text))
    }
}

/// The owner and the rights of what is at `path`, a link itself, as they are
/// kept.
fn access_of(path: &Path) -> String {
    let file = open_as_itself(path, READ_CONTROL).unwrap();
    let kept = Kept::of(&file).unwrap();
    text_of(
        kept.get(),
        OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
    )
    .unwrap()
}

/// Makes a folder with exactly these rights.
fn folder_with(path: &Path, rights: &str) {
    create(path, &Descriptor::parse(rights).unwrap()).unwrap();
}

/// What the app saw of the folder at `path`.
fn seen(path: &Path) -> Seen {
    match identity(path) {
        Ok((volume, file, _)) => Seen::There(volume, file),
        Err(_) => Seen::New,
    }
}

/// What is asked of the run by an app that looked at the folder just now.
fn ask<'a>(path: &'a Path, what: Use, sid: &'a str) -> Ask<'a> {
    Ask {
        path,
        what,
        sid,
        seen: Some(seen(path)),
    }
}

fn run(pc: &Pc, path: &Path, what: Use) -> Result<(), Stop> {
    give(&ask(path, what, &me()), pc, &|| false, &mut |_, _| true)
}

#[test]
fn a_new_folder_lets_in_this_user_and_administrators_only() {
    let pc = made_up();
    let me = me();
    // On a drive, where others may make folders too, and among the programs.
    for new in [pc.drive.join("oli"), pc.programs.join("oli server manager")] {
        assert_eq!(run(&pc.pc, &new, Use::Servers), Ok(()));
        let rights = access_of(&new);
        let wanted = format!("D:PAI(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        assert!(rights.ends_with(&wanted), "{rights}");
        // What is made in it is the user's to change, and nobody else's.
        std::fs::create_dir(new.join("world")).unwrap();
        std::fs::write(new.join("world").join("level.dat"), "level").unwrap();
        let inside = access_of(&new.join("world").join("level.dat"));
        assert!(inside.contains(&format!("(A;ID;FA;;;{me})")), "{inside}");
        assert_eq!(inside.matches('(').count(), 3, "{inside}");
    }
}

#[test]
fn others_do_not_even_read_a_new_folder_where_the_drive_would_let_them() {
    let pc = made_up();
    let me = me();
    // Below a drive as Windows has one that is not its own.
    let drive = pc.root.join("open");
    folder_with(
        &drive,
        &format!(
            "D:P(A;OICI;FA;;;{me})(A;OICIIO;SDGXGWGR;;;AU)(A;;0x1301bf;;;AU)(A;OICIIO;GXGR;;;BU)"
        ),
    );
    let pc = Pc {
        parents: vec![drive.to_str().unwrap().to_string()],
        ..pc.pc
    };
    let new = drive.join("oli");
    assert_eq!(run(&pc, &new, Use::Program), Ok(()));
    let rights = access_of(&new);
    let wanted = format!("D:PAI(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    assert!(rights.ends_with(&wanted), "{rights}");
    // It counts as given.
    assert!(is_given(&new));
}

#[test]
fn rights_are_added_and_nothing_that_was_there_goes() {
    let pc = made_up();
    let me = me();
    let entry = format!("(A;OICI;{MODIFY:#x};;;{me})");
    // One that takes over what the folder above lets in, as most do.
    let plain = pc.drive.join("plain");
    std::fs::create_dir(&plain).unwrap();
    // One with a refusal of its own, which goes before all that is allowed.
    let own = pc.drive.join("own");
    folder_with(
        &own,
        &format!("D:P(D;OICI;0x2;;;BG)(A;OICI;FA;;;SY)(A;;0x1200a9;;;BU)(A;OICI;FA;;;{me})"),
    );
    for folder in [&plain, &own] {
        let before = access_of(folder);
        assert!(!before.contains(&entry), "{before}");
        assert_eq!(run(&pc.pc, folder, Use::Backups), Ok(()));
        let after = access_of(folder);
        // The one entry more, and all the rest letter by letter: also how the
        // folder takes over from the one above.
        assert_eq!(after.replacen(&entry, "", 1), before, "{after}");
        // After the folder's own entries and before those it takes over.
        let at = after.find(&entry).unwrap();
        assert!(!after[..at].contains("ID;"), "{after}");
        let inherited = after[at + entry.len()..].matches('(').count();
        assert_eq!(inherited, after.matches("ID;").count(), "{after}");
        // Asked for once more, nothing is added twice.
        assert_eq!(run(&pc.pc, folder, Use::Backups), Ok(()));
        assert_eq!(access_of(folder), after);
    }
}

#[test]
fn a_folder_with_anything_in_it_is_not_given_for_any_use() {
    let pc = made_up();
    let elsewhere = pc.root.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let filled = |name: &str| {
        let folder = pc.drive.join(name);
        std::fs::create_dir(&folder).unwrap();
        folder
    };
    let file = filled("file");
    std::fs::write(file.join("server.properties"), "motd=a").unwrap();
    let folder = filled("folder");
    std::fs::create_dir(folder.join("empty")).unwrap();
    let link = filled("link");
    junction(&link.join("to"), &elsewhere);

    for full in [&file, &folder, &link] {
        let before = access_of(full);
        for what in Use::ALL {
            let why = match what {
                Use::Import => Never::Server,
                _ => Never::OthersFiles,
            };
            assert_eq!(run(&pc.pc, full, what), Err(Stop::Never(why)), "{full:?}");
        }
        assert_eq!(access_of(full), before);
    }
    // A file is no folder to give.
    let told = run(&pc.pc, &file.join("server.properties"), Use::Servers);
    assert_eq!(told, Err(Stop::Never(Never::Deeper)));
    std::fs::write(pc.drive.join("a file"), "a").unwrap();
    let told = run(&pc.pc, &pc.drive.join("a file"), Use::Servers);
    assert_eq!(told, Err(Stop::Never(Never::OthersFiles)));
}

#[test]
fn only_a_folder_right_on_a_drive_or_among_the_programs_is_given() {
    let pc = made_up();
    std::fs::create_dir(pc.drive.join("there")).unwrap();
    for (folder, why) in [
        (pc.drive.join(r"there\new"), Never::Deeper),
        (pc.drive.join(r"gone\new"), Never::Deeper),
        (pc.programs.join(r"Other\new"), Never::Deeper),
        (pc.programs.join(r"Other\app.exe.local"), Never::Deeper),
        (pc.drive.join(r"ProgramData\new"), Never::Deeper),
        (pc.drive.join(r"Users\me\new"), Never::Deeper),
        (pc.drive.join(r"Users\new"), Never::Deeper),
        (pc.drive.join(r"Windows\new"), Never::System),
        (pc.drive.join("Windows"), Never::System),
        (pc.drive.join("PROGRAM FILES"), Never::System),
        (pc.drive.join("Users"), Never::System),
        (pc.drive.join("ProgramData"), Never::System),
        (pc.drive.clone(), Never::Deeper),
    ] {
        for what in Use::ALL {
            assert_eq!(
                run(&pc.pc, &folder, what),
                Err(Stop::Never(why)),
                "{folder:?}"
            );
        }
        assert!(!folder.ends_with("new") || !folder.exists());
    }
    // A folder that is there and has nothing in it is given among the programs.
    std::fs::create_dir(pc.programs.join("empty")).unwrap();
    assert_eq!(
        run(&pc.pc, &pc.programs.join("empty"), Use::Program),
        Ok(())
    );
}

#[test]
fn a_folder_that_was_exchanged_meanwhile_is_not_given() {
    let pc = made_up();
    let me = me();
    let chosen = pc.drive.join("servers");
    let asked = |seen| Ask {
        path: &chosen,
        what: Use::Servers,
        sid: &me,
        seen: Some(seen),
    };
    let give = |ask: &Ask| give(ask, &pc.pc, &|| false, &mut |_, _| true);

    // It was not there when the user was asked, and is by now: it is not made,
    // and what is there is not taken for it.
    std::fs::create_dir(&chosen).unwrap();
    let before = access_of(&chosen);
    assert_eq!(give(&asked(Seen::New)), Err(Stop::Failed));
    assert_eq!(access_of(&chosen), before);

    // It was there, and another one is by now.
    let first = seen(&chosen);
    std::fs::remove_dir(&chosen).unwrap();
    std::fs::create_dir(pc.drive.join("between")).unwrap();
    std::fs::create_dir(&chosen).unwrap();
    assert_ne!(seen(&chosen), first);
    assert_eq!(give(&asked(first)), Err(Stop::Failed));
    assert_eq!(access_of(&chosen), before);
    // Or none: it is not made in its place.
    std::fs::remove_dir(&chosen).unwrap();
    assert_eq!(give(&asked(first)), Err(Stop::Failed));
    assert!(!chosen.exists());

    // Or it leads elsewhere.
    let elsewhere = pc.root.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let theirs = access_of(&elsewhere);
    junction(&chosen, &elsewhere);
    for seen in [Seen::New, first, seen(&elsewhere)] {
        assert_eq!(give(&asked(seen)), Err(Stop::Never(Never::Link)));
    }
    assert_eq!(access_of(&elsewhere), theirs);
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    std::fs::remove_dir(&chosen).unwrap();

    // Or the folder above it does.
    let link = pc.root.join("link");
    junction(&link, &pc.drive);
    let mut through = pc.pc.clone();
    through.parents.push(link.to_str().unwrap().to_string());
    let told = run(&through, &link.join("servers"), Use::Servers);
    assert_eq!(told, Err(Stop::Never(Never::Link)));
    assert!(!chosen.exists());
}

#[test]
fn nothing_gives_way_to_another_while_the_run_holds_it() {
    let pc = made_up();
    let there = pc.drive.join("there");
    std::fs::create_dir(&there).unwrap();
    for folder in [there.clone(), pc.drive.join("new")] {
        let mut tried = 0;
        let mut step = |step: Step, at: &Path| {
            assert_eq!(at, folder);
            // Neither the folder nor one above it, the made-up drive with them.
            for held in folder.ancestors().take_while(|held| *held != pc.root) {
                if held.exists() {
                    let aside = pc.root.join("aside");
                    assert!(std::fs::rename(held, &aside).is_err(), "{step:?} {held:?}");
                    assert!(std::fs::remove_dir(held).is_err(), "{step:?} {held:?}");
                    tried += 1;
                }
            }
            true
        };
        let went = give(
            &ask(&folder, Use::Servers, &me()),
            &pc.pc,
            &|| false,
            &mut step,
        );
        assert_eq!(went, Ok(()));
        assert!(tried >= 4, "{folder:?}: {tried}");
    }
}

#[test]
fn a_failure_gives_back_the_rights_and_takes_a_new_folder_away() {
    let pc = made_up();
    let me = me();
    let new = pc.drive.join("new");
    let there = pc.drive.join("there");
    std::fs::create_dir(&there).unwrap();
    let before = access_of(&there);
    let on_drive = || std::fs::read_dir(&pc.drive).unwrap().count();
    let entries = on_drive();

    // A step that fails once the folder is made, or once the entry is written.
    for stops in [Step::Made, Step::Written] {
        for folder in [&new, &there] {
            let mut reached = false;
            let mut step = |step: Step, _: &Path| {
                reached |= step == stops;
                step != stops
            };
            let went = give(
                &ask(folder, Use::Servers, &me),
                &pc.pc,
                &|| false,
                &mut step,
            );
            assert_eq!(went.is_err(), reached, "{stops:?} {folder:?}");
            if reached {
                assert_eq!(went, Err(Stop::Failed));
                assert!(!new.exists());
                assert_eq!(access_of(&there), before);
            } else {
                // A folder that was there is not made.
                assert_eq!((folder, stops), (&there, Step::Made));
                put_back_for_the_test(&there, &before);
            }
        }
    }
    // The time is over: before anything is changed, and before the last change.
    for calls_in_time in 0..2 {
        for folder in [&new, &there] {
            let asked = std::cell::Cell::new(0);
            let late = || asked.replace(asked.get() + 1) >= calls_in_time;
            let went = give(
                &ask(folder, Use::Servers, &me),
                &pc.pc,
                &late,
                &mut |_, _| true,
            );
            if calls_in_time == 1 && *folder == there {
                // It has one change only.
                assert_eq!(went, Ok(()));
                put_back_for_the_test(&there, &before);
            } else {
                assert_eq!(went, Err(Stop::Failed), "{calls_in_time} {folder:?}");
            }
            assert!(!new.exists());
            assert_eq!(access_of(&there), before);
        }
    }
    assert_eq!(on_drive(), entries);

    // A new folder that cannot be removed again is told apart: it is left as it
    // was made, without the entry for the user.
    let mut step = |step: Step, at: &Path| {
        if step == Step::Made {
            std::fs::write(at.join("theirs.txt"), "theirs").unwrap();
        }
        step != Step::Made
    };
    let went = give(&ask(&new, Use::Servers, &me), &pc.pc, &|| false, &mut step);
    assert_eq!(went, Err(Stop::NotPutBack));
    assert!(new.join("theirs.txt").is_file());
    assert!(!access_of(&new).contains(&format!("{MODIFY:#x}")));
}

/// Writes the rights a folder had in a test, as the owner may.
fn put_back_for_the_test(folder: &Path, rights: &str) {
    let dacl = &rights[rights.find("D:").unwrap()..];
    let done = std::process::Command::new("icacls")
        .arg(folder)
        .args(["/reset", "/Q"])
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
    assert!(access_of(folder).ends_with(dacl), "{}", access_of(folder));
}

#[test]
fn the_rights_go_to_who_is_logged_on_and_to_nobody_else() {
    let pc = made_up();
    let me = me();
    assert_eq!(session_user().as_deref(), Some(me.as_str()));
    let new = pc.drive.join("new");
    for sid in [
        // Another user's, a group's, everyone's: whatever its shape.
        "S-1-5-21-1-2-3-1001",
        "S-1-5-21-1-2-3-512",
        "S-1-5-32-544",
        "S-1-5-18",
        "S-1-1-0",
        "BA",
        "",
    ] {
        let asked = Ask {
            path: &new,
            what: Use::Servers,
            sid,
            seen: Some(Seen::New),
        };
        let went = give(&asked, &pc.pc, &|| false, &mut |_, _| true);
        assert_eq!(went, Err(Stop::Failed), "{sid}");
        assert!(!new.exists());
    }
}

#[test]
fn only_who_could_do_anything_anyway_is_trusted_as_the_owner() {
    let me = me();
    let asker = Sid::parse(&me).unwrap();
    // An administrator's own account made a folder for the user to have.
    let parent = Sid::parse("S-1-5-21-1-2-3-1002").unwrap();
    let third = Sid::parse("S-1-5-21-1-2-3-1003").unwrap();
    let owned_by = |owner: &str, agreed: &Sid| {
        let owner = Sid::parse(owner).unwrap();
        is_trusted(owner.0, &asker, agreed.0)
    };
    for owner in [me.as_str(), "S-1-5-32-544"] {
        assert!(owned_by(owner, &third), "{owner}");
        assert!(!is_windows(Sid::parse(owner).unwrap().0), "{owner}");
    }
    // What Windows made is there for Windows.
    for owner in ["S-1-5-18", INSTALLER] {
        assert!(!owned_by(owner, &third), "{owner}");
        assert!(is_windows(Sid::parse(owner).unwrap().0), "{owner}");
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
        assert!(!owned_by(owner, &third), "{owner}");
    }
    // The run is of the account that agreed: that one's folder is given too.
    assert!(owned_by("S-1-5-21-1-2-3-1002", &parent));
}

#[test]
fn who_will_agree_is_not_known_before_windows_asks() {
    // The app cannot make a folder of another account, so it is its own here:
    // what it says before the prompt does not depend on the owner at all.
    let pc = made_up();
    let me = me();
    let there = pc.drive.join("there");
    std::fs::create_dir(&there).unwrap();
    let asked = Ask {
        path: &there,
        what: Use::Servers,
        sid: &me,
        seen: None,
    };
    assert_eq!(look(&asked, &pc.pc), Ok(seen(&there)));
    assert_eq!(
        look(&ask(&pc.drive.join("new"), Use::Java, &me), &pc.pc),
        Ok(Seen::New)
    );
}

#[test]
fn windows_says_which_folders_are_its_own() {
    // Asked about a folder on the drive the temporary folders are on.
    let pc = made_up();
    let drive = &pc.root.to_str().unwrap()[..3];
    let told = this_pc(&Path::new(drive).join("new")).unwrap();
    assert_eq!(told.own.len(), 4);
    // The drive of the folder that is asked about, and the two of the programs.
    assert_eq!(told.parents.len(), 3);
    assert_eq!(told.parents[0], drive);
    assert_eq!(told.parents[1..], told.own[..2]);
    // Whose folders are whose: the one of who runs this is among them.
    let profiles = told.profiles.unwrap();
    assert!(profiles.len() > 1, "{}", profiles.len());
    assert!(profiles.iter().all(|folder| !folder.contains('%')));
    // What it makes is the administrators', for SYSTEM and them alone.
    assert_eq!(told.making, "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    assert!(this_pc(Path::new(r"\\pc\share\new")).is_none());
}

#[test]
fn an_empty_folder_that_is_the_place_of_a_profile_is_not_given() {
    let mut pc = made_up();
    let text = |path: PathBuf| path.to_str().unwrap().to_string();
    let home = pc.drive.join("home");
    let other = pc.drive.join("other");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&other).unwrap();
    let before = access_of(&home);
    // By the folder itself, however its path is written, and whoever owns it:
    // here the asking user. One whose folder is not there is passed over.
    pc.pc.profiles = Some(vec![
        text(pc.drive.join("gone")),
        text(pc.drive.join("HOME")).to_uppercase(),
        r"Z:\no such drive\user".to_string(),
    ]);
    for what in Use::ALL {
        let told = run(&pc.pc, &home, what);
        assert_eq!(told, Err(Stop::Never(Never::OtherUser)), "{what:?}");
    }
    assert_eq!(access_of(&home), before);
    assert_eq!(run(&pc.pc, &other, Use::Servers), Ok(()));
    // If it cannot be told whose folders are whose, nothing is given.
    pc.pc.profiles = None;
    let new = pc.drive.join("new");
    let empty = pc.drive.join("empty");
    std::fs::create_dir(&empty).unwrap();
    let rights = access_of(&empty);
    for folder in [&new, &empty] {
        assert_eq!(run(&pc.pc, folder, Use::Servers), Err(Stop::Failed));
    }
    assert!(!new.exists());
    assert_eq!(access_of(&empty), rights);
}

#[test]
fn a_new_folder_is_made_without_the_user_through_the_one_handle_that_made_it() {
    let mut pc = made_up();
    let me = me();
    // As Windows has it but for the owner, whom a test cannot make the
    // administrators: the user is not in the list.
    pc.pc.making = format!("O:{me}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    let new = pc.drive.join("oli");
    let mut shut = false;
    let mut step = |step: Step, at: &Path| {
        if step == Step::Made {
            // Not even its owner gets in by its name: nobody but SYSTEM and the
            // administrators is in its list, and the run goes by its handle.
            shut = std::fs::read_dir(at).is_err() && std::fs::write(at.join("in"), "").is_err();
            // It is held from the moment it is there.
            assert!(std::fs::rename(at, pc.root.join("aside")).is_err());
            assert!(std::fs::remove_dir(at).is_err());
        }
        true
    };
    let went = give(&ask(&new, Use::Servers, &me), &pc.pc, &|| false, &mut step);
    assert_eq!(went, Ok(()));
    assert!(shut);
    let rights = access_of(&new);
    let wanted = format!("D:PAI(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    assert_eq!(rights, format!("O:{me}{wanted}"));

    // In a name of other case nothing is made beside it: it is there.
    let told = Ask {
        path: &pc.drive.join("OLI"),
        what: Use::Servers,
        sid: &me,
        seen: Some(Seen::New),
    };
    let went = give(&told, &pc.pc, &|| false, &mut |_, _| true);
    assert_eq!(went, Err(Stop::Never(Never::Link)));
    assert_eq!(std::fs::read_dir(&new).unwrap().count(), 0);
}

#[test]
fn only_a_drive_that_keeps_rights_is_asked_about() {
    let pc = made_up();
    let folder = open_as_itself(&pc.drive, LOOK).unwrap();
    assert!(keeps_rights(&folder).unwrap());
    // What cannot be asked is not taken for a drive that does.
    let nothing = File::open("NUL").unwrap();
    assert!(keeps_rights(&nothing).is_err());
}

#[test]
fn an_entry_that_was_written_is_taken_out_if_the_new_folder_cannot_be_removed() {
    let pc = made_up();
    let me = me();
    let new = pc.drive.join("new");
    // Something is put into it as soon as the user is let in.
    let mut step = |step: Step, at: &Path| {
        if step == Step::Written {
            std::fs::write(at.join("theirs.txt"), "theirs").unwrap();
        }
        step != Step::Written
    };
    let went = give(&ask(&new, Use::Servers, &me), &pc.pc, &|| false, &mut step);
    assert_eq!(went, Err(Stop::NotPutBack));
    assert!(new.join("theirs.txt").is_file());
    // It is left as it was made.
    assert_eq!(access_of(&new), pc.pc.making);
}

#[test]
fn the_marks_of_the_list_are_looked_at_once_it_is_written() {
    let pc = made_up();
    let me = me();
    let marks = |folder: &Path| {
        let file = open_as_itself(folder, LOOK).unwrap();
        let kept = Kept::of(&file).unwrap();
        list_of(kept.get()).unwrap().1
    };
    // One that takes over from the folder above, and one that does not.
    let plain = pc.drive.join("plain");
    std::fs::create_dir(&plain).unwrap();
    let own = pc.drive.join("own");
    folder_with(&own, &format!("D:P(A;OICI;FA;;;{me})"));
    for folder in [&plain, &own] {
        let before = marks(folder);
        // Taken back after the entry was written, and then left in.
        for stops in [true, false] {
            let mut step = |step: Step, _: &Path| !(stops && step == Step::Written);
            let went = give(&ask(folder, Use::Java, &me), &pc.pc, &|| false, &mut step);
            assert_eq!(went.is_err(), stops);
            assert_eq!(marks(folder), before, "{folder:?} {stops}");
        }
        // Each mark that differs from what was meant is found.
        let file = open_as_itself(folder, LOOK).unwrap();
        let kept = Kept::of(&file).unwrap();
        let (list, control) = list_of(kept.get()).unwrap();
        assert!(kept_as(&file, list, control));
        for mark in [SE_DACL_PROTECTED, SE_DACL_AUTO_INHERITED] {
            assert!(!kept_as(&file, list, control ^ mark), "{mark:#x}");
        }
        // Windows drops this one from a list that is written through a handle,
        // so a folder is not refused for it.
        let file = open_as_itself(folder, GIVE).unwrap();
        write(&file, list, control | SE_DACL_DEFAULTED).unwrap();
        assert_eq!(marks(folder), before);
        assert!(kept_as(&file, list, control | SE_DACL_DEFAULTED));
    }
}

#[test]
fn the_place_of_a_profile_is_opened_only_on_a_drive_of_this_pc() {
    let pc = made_up();
    let home = pc.drive.join("home");
    std::fs::create_dir(&home).unwrap();
    let home = home.to_str().unwrap();
    assert!(on_this_pc(home));
    // A share, another spelling, a device, half a path: no folder that can be
    // given is written so.
    let spelled = format!(r"\\?\{home}");
    for other in [
        r"\\server\share\Users\a",
        r"\\?\UNC\server\share\Users\a",
        r"\\.\C:\Users\a",
        r"C:Users\a",
        r"Users\a",
        r"C:\Users\nul",
        "",
        &spelled,
    ] {
        assert!(!on_this_pc(other), "{other}");
    }
    // And it is not opened to see.
    let folder = open_as_itself(Path::new(home), LOOK).unwrap();
    assert!(!is_profile(&folder, std::slice::from_ref(&spelled)).unwrap());
    assert!(is_profile(&folder, &[spelled, home.to_uppercase()]).unwrap());
}

#[test]
fn only_what_windows_says_is_filled_into_the_place_of_a_profile() {
    // Not the folder of Windows on this PC, nor what the environment says.
    let windows = r"D:\Win";
    let to = |kept| filled(kept, windows);
    assert_eq!(
        to(r"%SystemRoot%\ServiceProfiles\a").as_deref(),
        Some(r"D:\Win\ServiceProfiles\a")
    );
    assert_eq!(to(r"%systemdrive%\Users\a").as_deref(), Some(r"D:\Users\a"));
    assert_eq!(to(r"C:\Users\a").as_deref(), Some(r"C:\Users\a"));
    // Any other name could be set by who starts the run.
    for other in [
        r"%USERPROFILE%\a",
        r"%TEMP%",
        r"%SystemRoot%\%USERNAME%",
        r"%SystemRoot\a",
        r"%%\a",
    ] {
        assert_eq!(to(other), None, "{other}");
    }
}
