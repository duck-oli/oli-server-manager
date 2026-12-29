//! `tools/launcher.iss` names by hand what the launcher goes by: its mutex, the
//! address it is opened by, and its folders. Setup itself is tried by hand.

use std::{collections::BTreeSet, fs, path::Path};

use mcsm_core::update::Places;
use mcsm_launcher::{
    choices::{Choices, FOLDERS},
    paths::{APP_ID, Paths},
    shown::{Id, Own},
};

fn id(server: &str) -> Id {
    Id {
        host: [1; 32],
        server: server.into(),
    }
}

fn script() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/launcher.iss");
    fs::read_to_string(path).unwrap()
}

/// The lines of a section that say something: no comments, and nothing for the preprocessor.
fn section<'a>(script: &'a str, name: &str) -> Vec<&'a str> {
    let head = format!("[{name}]");
    let lines = script.lines().skip_while(|line| *line != head).skip(1);
    lines
        .take_while(|line| !line.starts_with('['))
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with([';', '#']))
        .collect()
}

/// What the preprocessor leaves of the script for the real setup, or for a trial
/// one. Only `TryOut` tells the two apart; the other blocks are taken as they stand.
fn seen(script: &str, trial: bool) -> String {
    let mut open = Vec::new();
    let mut left = String::new();
    for line in script.lines() {
        let word = line.trim_start();
        if let Some(name) = word.strip_prefix("#ifdef ") {
            open.push(name != "TryOut" || trial);
        } else if let Some(name) = word.strip_prefix("#ifndef ") {
            open.push(name != "TryOut" || !trial);
        } else if word.starts_with("#endif") {
            open.pop();
        } else if open.iter().all(|&kept| kept) {
            left.push_str(line);
            left.push('\n');
        }
    }
    left
}

#[test]
fn a_trial_setup_stands_beside_the_real_one_and_leaves_its_data_alone() {
    let script = script();
    let (real, trial) = (seen(&script, false), seen(&script, true));
    // A name of its own, whatever was given: its program folder and shortcuts go by it.
    let own = r#"#define AppName AppName + " trial""#;
    let named = |script: &str| script.lines().any(|line| line.trim() == own);
    assert!(named(&trial) && !named(&real));
    let folder = r"DefaultDirName={autopf}\{#AppName}";
    assert!(section(&trial, "Setup").contains(&folder));
    // It takes no links, starts nothing, and its removal has no code to run.
    for name in ["Registry", "Run", "Code"] {
        assert!(!section(&real, name).is_empty(), "{name}");
        let left = section(&trial, name);
        assert!(left.is_empty(), "{name}: {left:#?}");
    }
}

#[test]
fn what_was_chosen_and_is_still_there_is_said_once_at_the_end() {
    let script = script();
    let code = section(&script, "Code");
    let words: Vec<usize> = (0..code.len())
        .filter(|&at| code[at].contains("일부를 지우지 못했습니다."))
        .collect();
    let [said] = words[..] else {
        panic!("{words:?}");
    };
    let folder = r"+ #13#10 + '%LOCALAPPDATA%\oli-launcher'";
    assert!(code[said].contains(folder), "{}", code[said]);
    assert_eq!(code[said - 1], "if Left then");
    let last = code.iter().rposition(|line| line.contains(" then Gone('"));
    assert!(last.unwrap() < said);
    // Whatever of a chosen folder is still there counts, but what is kept for a game.
    let check = "if (FileExists(Path) or DirExists(Path)) and not HoldsSaved(Path) then";
    let at = code.iter().position(|line| *line == check).unwrap();
    assert_eq!(code[at + 1], "Left := True;");
}

#[test]
fn where_nothing_is_chosen_the_data_folder_stays_as_it_is() {
    let script = script();
    let code = section(&script, "Code");
    let guard = "if not (RemoveDownloads or RemoveRecords or RemoveGames) then";
    let at = code.iter().position(|line| *line == guard).unwrap();
    assert_eq!(code[at + 1], "exit;");
    let first = code
        .iter()
        .position(|line| line.contains(" then Gone('") || line.contains("RemoveDir(Data())"));
    assert!(at < first.unwrap());
}

#[test]
fn setup_waits_for_a_launcher_that_runs_and_asks_for_no_rights() {
    let script = script();
    let setup = section(&script, "Setup");
    // The mutex `mcsm_core::single` makes for who runs.
    let mutex = format!("AppMutex={APP_ID}-running");
    assert!(setup.contains(&mutex.as_str()), "{setup:?}");
    assert!(setup.contains(&"PrivilegesRequired=lowest"), "{setup:?}");
    assert!(!script.contains("PrivilegesRequiredOverridesAllowed"));
    assert!(setup.contains(&"CloseApplications=no"), "{setup:?}");
}

#[test]
fn the_address_of_a_link_opens_the_launcher_and_goes_with_it() {
    let script = script();
    let registry = section(&script, "Registry");
    let key = format!(r#"Root: HKCU; Subkey: "Software\Classes\{APP_ID}"#);
    let named = |below: &str, value: &str| {
        let start = format!(r#"{key}{below}"; ValueType: string; "#);
        let found = registry
            .iter()
            .any(|line| line.starts_with(&start) && line.contains(value));
        assert!(found, "{below} {value} in {registry:#?}");
    };
    named("", r#"ValueData: "URL:{#AppName}"; Flags: uninsdeletekey"#);
    named("", r#"ValueName: "URL Protocol"; ValueData: """#);
    // The exe and what it is given, each in quotes of its own: an address with a
    // space in it stays one argument.
    named(
        r"\shell\open\command",
        r#"ValueData: """{app}\{#ExeName}"" ""%1""""#,
    );
    // Nothing of another user, and nothing that takes an administrator.
    assert!(
        registry.iter().all(|line| line.starts_with("Root: HKCU;")),
        "{registry:#?}"
    );
}

#[test]
fn every_folder_of_the_launcher_goes_only_by_its_own_question() {
    let script = script();
    let code = section(&script, "Code");
    let gone: BTreeSet<(&str, &str)> = code
        .iter()
        .filter_map(|line| {
            let (asked, folder) = line.strip_prefix("if Remove")?.split_once(" then Gone('")?;
            Some((folder.strip_suffix("');")?, asked))
        })
        .collect();
    assert_eq!(
        gone.iter().copied().collect::<Vec<_>>(),
        [
            ("cache", "Downloads"),
            ("games", "Games"),
            ("java", "Downloads"),
            ("log", "Records"),
            ("minecraft", "Downloads"),
            ("state", "Records"),
            ("tmp", "Downloads"),
        ]
    );
    // No folder the launcher makes is left out of the questions.
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    for folder in fs::read_dir(&paths.root).unwrap() {
        let name = folder.unwrap().file_name().into_string().unwrap();
        assert!(gone.iter().any(|(one, _)| *one == name), "{name}");
    }
    // What the friend made stays unless it is chosen.
    for kept in ["RemoveRecords := False;", "RemoveGames := False;"] {
        assert!(code.contains(&kept), "{kept}");
    }
    assert!(!code.contains(&"RemoveGames := True;"));
    assert!(!code.contains(&"RemoveRecords := True;"));
}

/// 게임 파일과 Java would take a game folder the friend set inside one of its folders.
#[test]
fn a_saved_game_folder_is_never_cleared() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    // As the launcher writes them.
    let (folder, id) = (paths.cache.join("내 월드"), id("lab"));
    fs::create_dir(&folder).unwrap();
    let mut choices = Choices::open(&paths).unwrap();
    let own = Own {
        folder: Some(folder.clone()),
        ..Own::default()
    };
    choices.set(&id, own);
    choices.save().unwrap();
    let list = paths.state.join(FOLDERS);
    let listed = || fs::read_to_string(&list).unwrap();
    // With the mark by which the installer knows UTF-8, one to a line.
    let lines: Vec<String> = listed()
        .strip_prefix('\u{feff}')
        .expect("the mark")
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        lines.contains(&folder.to_string_lossy().into_owned()),
        "{lines:?}"
    );
    // One that was set before there was such a list is in it from the next start.
    fs::remove_file(&list).unwrap();
    Choices::open(&paths).unwrap();
    assert!(listed().contains("내 월드"));
    // What cannot be read does not empty it.
    fs::write(paths.state.join("choices.json"), "no").unwrap();
    Choices::open(&paths).unwrap();
    assert!(listed().contains("내 월드"));
    // And the removal reads it there, before it takes a folder.
    let script = script();
    let code = section(&script, "Code");
    let read = format!(r"Data() + '\state\{FOLDERS}'");
    assert!(code.iter().any(|line| line.contains(&read)), "{read}");
    let at = |line: &str| {
        let found = code.iter().position(|one| *one == line);
        found.unwrap_or_else(|| panic!("{line}"))
    };
    assert!(at("if IsLink(Path) or IsSaved(Path) then") > at("procedure Clear(Path: String);"));
    // Where there are choices and no list of them can be read, a game folder could be
    // in any of the downloads: they stay, and that is said.
    at(r"Result := not FileExists(Data() + '\state\choices.json');");
    let asked = at("if not ReadSaved() and RemoveDownloads then");
    let stays = [
        "begin",
        "RemoveDownloads := False;",
        "Left := True;",
        "end;",
    ];
    assert_eq!(code[asked + 1..asked + 5], stays);
    assert!(asked < at("if RemoveDownloads then Gone('minecraft');"));
}

/// What an update leaves beside the exe would keep the program's folder.
#[test]
fn what_an_update_leaves_goes_with_the_launcher() {
    let script = script();
    let exe = script
        .lines()
        .find_map(|line| line.strip_prefix("#define ExeName "))
        .unwrap()
        .trim_matches('"');
    let gone = section(&script, "UninstallDelete");
    for left in Places::of(Path::new(exe)).leftovers() {
        let line = format!(
            r#"Type: files; Name: "{{app}}\{{#ExeName}}{}""#,
            left.to_str().unwrap().strip_prefix(exe).unwrap()
        );
        assert!(gone.contains(&line.as_str()), "{line} not in {gone:#?}");
    }
}

/// The licenses of what is in the exe go where it goes.
#[test]
fn setup_puts_the_licenses_beside_the_launcher() {
    let script = script();
    let line = r#"Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion"#;
    assert!(section(&script, "Files").contains(&line));
}
