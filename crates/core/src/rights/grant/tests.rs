use std::path::PathBuf;

use windows_sys::Win32::Security::OWNER_SECURITY_INFORMATION;

use super::*;
use crate::elevated::place::resolved;
use crate::files::handles::identity;
use crate::install::private::tests::junction;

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
    };
    MadeUp {
        programs: drive.join("Program Files"),
        _temp: temp,
        root,
        drive,
        pc,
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
        let wanted = format!("D:PAI(A;OICI;{MODIFY:#x};;;{me})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        assert!(rights.ends_with(&wanted), "{rights}");
        // What is made in it is the user's to change, and nobody else's.
        std::fs::create_dir(new.join("world")).unwrap();
        std::fs::write(new.join("world").join("level.dat"), "level").unwrap();
        let inside = access_of(&new.join("world").join("level.dat"));
        assert!(
            inside.contains(&format!("(A;ID;{MODIFY:#x};;;{me})")),
            "{inside}"
        );
        assert_eq!(inside.matches('(').count(), 3, "{inside}");
    }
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

    // A new folder that cannot be removed again is told apart: it is left for
    // SYSTEM and administrators alone.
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
    for owner in [me.as_str(), "S-1-5-18", "S-1-5-32-544", INSTALLER] {
        assert!(owned_by(owner, &third), "{owner}");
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
    let var = |name: &str| std::env::var(name).unwrap().to_lowercase();
    let pc = this_pc(Path::new(r"D:\new")).unwrap();
    assert_eq!(pc.windows.to_lowercase(), var("SystemRoot"));
    assert_eq!(pc.own.len(), 4);
    assert!(
        pc.own
            .iter()
            .any(|folder| folder.to_lowercase() == var("ProgramData"))
    );
    // The drive of the folder that is asked about, and the two of the programs.
    assert_eq!(pc.parents.len(), 3);
    assert_eq!(pc.parents[0], r"D:\");
    assert!(
        pc.parents
            .iter()
            .any(|folder| folder.to_lowercase() == var("ProgramFiles"))
    );
    assert!(this_pc(Path::new(r"\\pc\share\new")).is_none());
}
